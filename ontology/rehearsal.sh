#!/usr/bin/env bash
# Fast ont-sql v55 schema rehearsal for ontology/work.schema.json.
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


# 1. Seed roles.json from deploy/roles.json and install work@58 into the fresh ont-sql store.
roles_doc = json.loads(ROLES_SRC.read_text(encoding="utf-8"))["principals"]
assert roles_doc["uid:970"] == ["rule"] and "rule" not in roles_doc["uid:0"], roles_doc
all_roles = sorted(set(roles_doc["uid:0"]) | {"rule"})
principals = {"uid:0": all_roles}
if os.geteuid() != 0:
    principals[f"uid:{os.geteuid()}"] = all_roles
(STORE / "roles.json").write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
(STORE / "roles.json").chmod(0o644)

schema = json.loads(SCHEMA.read_text(encoding="utf-8"))
assert schema["version"] == 59, schema["version"]
inst = ok(["schema", "install", str(SCHEMA)])
assert inst["result"]["domain"] == "work" and inst["result"]["version"] == 59 and (STORE / "work.sqlite").is_file(), inst

desc = ok(["describe"])
assert desc["schema"]["work"]["version"] == 59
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
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="intent_not_open_for_units",
        body={"action_type": "add_unit", "request_id": "unit-draft", "agent": "rehearsal", "session": "rehearsal-lead", "role": "lead",
              "parameters": {"unit": oid("unit", "u-refused"), "lane": "objective", "class": "plain", "intent": intent_id, "objective": "Blocked."}})
apply("add_criterion", "crit-1", {"intent": intent_id, "statement": "All 5 SQL functions answer.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"})
yes_id = created(apply("record_request", "req-yes", dict(req_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 5))), "request")
apply("route_request", "route-yes", {"request": yes_id, "subject": intent_id})
apply("confirm_intent", "confirm-1", {"intent": intent_id, "by": yes_id})

apply("add_unit", "unit-obj", {"unit": oid("unit", "u-obj"), "lane": "objective", "class": "plain", "intent": intent_id, "objective": "Objective unit."})
small_req = created(apply("record_request", "req-small", dict(req_p, words="Small unit.")), "request")
unit_id = oid("unit", "u-v30")
tier = {"runtime": "claude", "model": "fixture-model", "effort": "medium"}
apply("add_unit", "unit-small", {"unit": unit_id, "lane": "small", "class": "plain", "origin": small_req, "objective": "Live unit.",
                                 "repository": "owner/repo", "write_set": ["src/**"], "acceptance": [{"check": "./check", "kind": "invariant"}],
                                 "implementer": tier, "verifier": tier})
apply("ready_unit", "unit-ready", {"unit": unit_id})
apply("start_unit", "unit-start", {"unit": unit_id}, role="dispatch")

run_id = created(apply("start_run", "run-start", {"unit": unit_id, "role": "implementer", "runtime": "claude", "model": "fixture-model", "effort": "medium"}, role="dispatch"), "run")
apply("close_run", "run-close", {"run": run_id, "state": "ok", "input_tokens": 1000, "output_tokens": 500, "settled_usd_micros": 2500000}, role="dispatch")
host_id = oid("host", "pc")
apply("declare_host", "host-pc", {"host": host_id, "node": "pc-tailnet", "machine": "linux-x86_64"})

# 3. The work@30 actions that version 46 keeps (it removed record_session_event, record_disposition and
# record_release_plan, which nothing applied).
sess_id = oid("agent_session", "sess-v30")
apply("start_agent_session", "sess-1", {"agent_session": sess_id, "unit": unit_id, "intent": intent_id, "risk_tier": "high",
                                        "runtime": "claude", "model": "fixture-model", "effort": "high", "account": "acct-a"}, role="dispatch")
apply("transition_agent_session", "sess-2", {"agent_session": sess_id, "state": "waiting_signal", "signal_kind": "review_ready", "ledger_seq": 2}, role="dispatch")
apply("upsert_automation_rule", "rule-1", {"automation_rule": oid("automation_rule", "rule-v30"), "event_kind": "review_ready",
                                           "condition": "state == waiting_signal", "effect_action": "resume_session", "enabled": True, "cooldown_seconds": 60}, role="dispatch")
apply("record_check_run", "chk-1", {"unit": unit_id, "host": host_id, "command": "./check", "exit_code": 0,
                                    "duration_seconds": 8, "lock_wait_seconds": 1, "started_at": "2026-11-29T00:00:00Z",
                                    "ended_at": "2026-11-29T00:00:08Z"}, role="dispatch")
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

refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="session_not_found",
        body={"action_type": "transition_agent_session", "request_id": "sess-missing", "agent": "rehearsal", "session": "rehearsal-dispatch",
              "role": "dispatch", "parameters": {"agent_session": oid("agent_session", "absent"), "state": "running", "ledger_seq": 1}})

# 5. Views: intents_open and units_live.
v_intents = ok(["render"], body={"view": "intents_open", "args": {}})
v_intents = v_intents.get("result", v_intents)
assert v_intents["rows"] == 1 and "rehearsal-v30" in v_intents["markdown"], v_intents
v_units = ok(["render"], body={"view": "units_live", "args": {}})
v_units = v_units.get("result", v_units)
assert v_units["rows"] == 1 and "u-v30" in v_units["markdown"], v_units

# 6. The work@30 SQL functions that version 46 keeps (it removed sql_release_plans).
fn_cost = fn("sql_cost_by_role", {}, "measure")
assert fn_cost == [{"role": "implementer", "runs": 1, "usd": "2.500000", "messages": 0}], fn_cost

fn_trace = fn("sql_unit_trace", {"unit": "u-v30"}, "dispatch")
assert fn_trace == [{"unit_key": "u-v30", "state": "running", "class": "plain", "rounds": 0,
                     "runs_count": 1, "reviews_count": 0, "open_findings": 0, "last_verdict": ""}], fn_trace

fn_host = fn("sql_check_host", {"host": "pc"}, "deliver")
assert fn_host == {"host": "pc", "declared": True, "answers": False, "free": False, "active_holds": 0, "admitted": True}, fn_host
apply("set_hold", "hold-pc", {"subject": host_id, "effect": "dispatch", "until": "rehearsal complete"})
fn_host_held = fn("sql_check_host", {"host": "pc"}, "deliver")
assert fn_host_held["active_holds"] == 1 and fn_host_held["admitted"] is False, fn_host_held

fn_sess = fn("sql_open_sessions", {"risk_tier": "high"}, "watch")
assert fn_sess == [{"id": "sess-v30", "state": "waiting_signal", "risk_tier": "high", "runtime": "claude",
                    "model": "fixture-model", "effort": "high", "account": "acct-a", "signal_kind": "review_ready", "ledger_seq": 2}], fn_sess

# 7. work@31 additions: credit_pool, upsert_credit_pool, view credit_pools, and 3 SQL decision functions.
pool_5h = oid("credit_pool", "agy-ultra-5h")
pool_monthly = oid("credit_pool", "gcp-genai-monthly")
pool_gpu = oid("credit_pool", "colab-gpu-monthly")
apply("upsert_credit_pool", "pool-1", {"credit_pool": pool_5h, "provider": "provider-a", "pool_kind": "rolling_5h",
                                       "remaining_pct": 80, "remaining_units": "80pct", "resets_at": "2026-12-08T15:00:00Z", "priority": 10}, role="watch")
apply("upsert_credit_pool", "pool-2", {"credit_pool": pool_monthly, "provider": "provider-b", "pool_kind": "monthly_credit",
                                       "remaining_pct": 65, "remaining_units": "100usd", "expires_at": "2026-12-12T00:00:00Z", "priority": 20}, role="measure")
apply("upsert_credit_pool", "pool-3", {"credit_pool": pool_gpu, "provider": "provider-c", "pool_kind": "gpu_unit",
                                       "remaining_pct": 90, "remaining_units": "400u", "priority": 30}, role="lead")

v_pools = ok(["render"], body={"view": "credit_pools", "args": {}})
v_pools = v_pools.get("result", v_pools)
assert v_pools["rows"] == 3 and "agy-ultra-5h" in v_pools["markdown"] and "gcp-genai-monthly" in v_pools["markdown"], v_pools

fn_route_high = fn("sql_route_model", {"risk_tier": "high"}, "dispatch")
assert len(fn_route_high) == 3 and fn_route_high[0]["pool_key"] == "agy-ultra-5h" and fn_route_high[0]["tier_rank"] == 1, fn_route_high
assert fn_route_high[0]["recommended_tier"] == "frontier_high" and fn_route_high[1]["pool_key"] == "gcp-genai-monthly", fn_route_high

# Deplete rolling_5h below 15% and verify monthly_credit takes priority 1.
apply("upsert_credit_pool", "pool-1-low", {"credit_pool": pool_5h, "provider": "provider-a", "pool_kind": "rolling_5h",
                                           "remaining_pct": 10, "remaining_units": "10pct", "resets_at": "2026-12-08T15:00:00Z", "priority": 10}, role="watch")
fn_route_fallback = fn("sql_route_model", {"risk_tier": "low"}, "measure")
assert fn_route_fallback[0]["pool_key"] == "gcp-genai-monthly" and fn_route_fallback[0]["recommended_tier"] == "fast_low", fn_route_fallback
assert fn_route_fallback[-1]["pool_key"] == "agy-ultra-5h" and fn_route_fallback[-1]["route_reason"] == "depleted_fallback", fn_route_fallback

# sql_merge_clearance: running unit -> blocked (unit_not_accepted); after accept + review -> clear; with hold -> blocked.
mc_running = fn("sql_merge_clearance", {"unit": "u-v30"}, "deliver")
assert mc_running["clearance"] == "blocked" and mc_running["reason"] == "unit_not_accepted", mc_running

head_sha = "c" * 40
apply("record_head", "head-1", {"unit": unit_id, "head": head_sha, "writers": ["rehearsal-writer"]}, role="dispatch")
rev_id = created(apply("start_unit_review", "rev-1", {"kind": "packet", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                      "prompt": "/tmp/p.md", "prompt_sha256": "d" * 64, "unit": unit_id, "round": 1}, role="dispatch"), "review")
apply("close_unit_review", "rev-1-close", {"review": rev_id, "verdict": "accept", "report": "/tmp/r.md", "report_sha256": "e" * 64,
                                           "session": "rehearsal-reviewer", "unit": unit_id}, role="dispatch")
apply("accept_unit", "acc-1", {"unit": unit_id, "head": head_sha}, role="dispatch")
mc_clear = fn("sql_merge_clearance", {"unit": "u-v30"}, "lead")
assert mc_clear["clearance"] == "clear" and mc_clear["reason"] == "all_gates_clear" and mc_clear["accepted_reviews"] == 1, mc_clear

hold_u = created(apply("set_hold", "hold-u", {"subject": unit_id, "effect": "merge", "until": "rehearsal"}), "hold")
mc_held = fn("sql_merge_clearance", {"unit": "u-v30"}, "watch")
assert mc_held["clearance"] == "blocked" and mc_held["reason"] == "active_hold" and mc_held["active_holds"] == 1, mc_held
lift_req = created(apply("record_request", "req-lift-u", dict(req_p, words="Lift the rehearsal hold.", record="/tmp/rehearsal.jsonl", said_at=utc(NOW + 5))), "request")
word_u = created(apply("grant_owner_word", "word-u", {"request": lift_req, "act_class": "hold_lift", "hold": hold_u}), "owner_word")
apply("lift_hold", "lift-u", {"hold": hold_u, "reason": "done", "owner_word": word_u})

# sql_stop_disposition: 1 review -> continue; 2 reviews -> escalate; 3 reviews -> stop.
sd_1 = fn("sql_stop_disposition", {"unit": "u-v30"}, "dispatch")
assert sd_1["disposition"] == "continue" and sd_1["review_rounds"] == 1, sd_1
rev_2 = created(apply("start_unit_review", "rev-2", {"kind": "packet", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                     "prompt": "/tmp/p2.md", "prompt_sha256": "d" * 64, "unit": unit_id, "round": 2}, role="dispatch"), "review")
apply("close_unit_review", "rev-2-close", {"review": rev_2, "verdict": "revise", "report": "/tmp/r2.md", "report_sha256": "e" * 64,
                                           "session": "rehearsal-reviewer-2", "unit": unit_id}, role="dispatch")
sd_2 = fn("sql_stop_disposition", {"unit": "u-v30"}, "watch")
assert sd_2["disposition"] == "escalate" and sd_2["review_rounds"] == 2, sd_2
rev_3 = created(apply("start_unit_review", "rev-3", {"kind": "packet", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                     "prompt": "/tmp/p3.md", "prompt_sha256": "d" * 64, "unit": unit_id, "round": 3}, role="dispatch"), "review")
apply("close_unit_review", "rev-3-close", {"review": rev_3, "verdict": "revise", "report": "/tmp/r3.md", "report_sha256": "e" * 64,
                                           "session": "rehearsal-reviewer-3", "unit": unit_id}, role="dispatch")
sd_3 = fn("sql_stop_disposition", {"unit": "u-v30"}, "lead")
assert sd_3["disposition"] == "stop" and sd_3["reason"] == "review_round_cap_reached" and sd_3["review_rounds"] == 3, sd_3

# 8. work@32 additions: eval_runs view, sql_units_owing_use, and sql_work_brief.
v_evals = ok(["render"], body={"view": "eval_runs", "args": {}})
v_evals = v_evals.get("result", v_evals)
assert v_evals["rows"] == 1 and "intake" in v_evals["markdown"] and "10000" in v_evals["markdown"], v_evals

# Merge an objective unit with a required `use` and verify sql_units_owing_use + sql_work_brief.
u_use = oid("unit", "u-owing")
apply("add_unit", "unit-owing-add", {"unit": u_use, "lane": "objective", "class": "plain", "intent": intent_id,
                                     "objective": "Verify owing use.", "use": "Run rehearsal proof.",
                                     "repository": "owner/repo", "write_set": ["src/**"],
                                     "acceptance": [{"check": "./check", "kind": "invariant"}],
                                     "implementer": tier, "verifier": tier})
plan_rev = created(apply("start_unit_review", "plan-rev-1", {"kind": "plan", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                             "prompt": "/tmp/pp.md", "prompt_sha256": "d" * 64, "intent": intent_id, "round": 1}, role="dispatch"), "review")
apply("close_unit_review", "plan-rev-1-close", {"review": plan_rev, "verdict": "accept", "report": "/tmp/pr.md", "report_sha256": "e" * 64,
                                                "session": "rehearsal-reviewer"}, role="dispatch")
apply("ready_unit", "unit-owing-ready", {"unit": u_use, "intent": intent_id})
apply("start_unit", "unit-owing-start", {"unit": u_use, "intent": intent_id}, role="dispatch")
apply("record_head", "unit-owing-head", {"unit": u_use, "head": head_sha, "writers": ["rehearsal-writer"]}, role="dispatch")
rev_use = created(apply("start_unit_review", "unit-owing-rev", {"kind": "packet", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                                "prompt": "/tmp/pu.md", "prompt_sha256": "d" * 64, "unit": u_use, "round": 1}, role="dispatch"), "review")
apply("close_unit_review", "unit-owing-rev-close", {"review": rev_use, "verdict": "accept", "report": "/tmp/ru.md", "report_sha256": "e" * 64,
                                                    "session": "rehearsal-reviewer", "unit": u_use}, role="dispatch")
apply("accept_unit", "unit-owing-acc", {"unit": u_use, "head": head_sha}, role="dispatch")
apply("merge_unit", "unit-owing-merge", {"unit": u_use, "head": head_sha, "merged_commit": head_sha, "intent": intent_id}, role="dispatch")

owing_before = fn("sql_units_owing_use", {}, "watch")
assert len(owing_before) == 1 and owing_before[0]["unit_key"] == "u-owing" and owing_before[0]["intent_key"] == "rehearsal-v30", owing_before

brief = fn("sql_work_brief", {}, "lead")
assert len(brief) == 1, brief
row = brief[0]
assert row["intent_key"] == "rehearsal-v30" and row["status"] == "confirmed", row
assert row["units_merged"] == 1 and row["units_draft"] == 1 and row["units_owing_use"] == 1, row
assert row["active_holds"] == 1 and row["open_findings"] == 0 and row["top_credit_pool"] == "gcp-genai-monthly", row

apply("record_use", "unit-owing-used", {"unit": u_use, "evidence": "Verified in rehearsal."})
owing_after = fn("sql_units_owing_use", {}, "measure")
assert owing_after == [], owing_after

brief_after = fn("sql_work_brief", {}, "dispatch")
assert len(brief_after) == 1 and brief_after[0]["units_owing_use"] == 0, brief_after

# 9. work@33 additions: sql_owner_words, sql_waste, sql_relevels, and measure record_check_run.
apply("record_check_run", "chk-2", {"host": host_id, "command": "./check", "duration_seconds": 12, "lock_wait_seconds": 0,
                                    "started_at": "2026-11-29T00:01:00Z", "ended_at": "2026-11-29T00:01:12Z",
                                    "reason": "door_refused", "reported_by": "rehearsal"}, role="measure")
words_fn = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "lead")
assert {"count": 1, "key": "with_word", "measure": "holds_lifted"} in words_fn, words_fn
assert {"count": 1, "key": "hold_lift/used", "measure": "words"} in words_fn, words_fn
waste_fn = fn("sql_waste", {"since": "2026-11-29T00:00:00Z", "until": "2026-11-29T01:00:00Z"}, "measure")
assert {"count": 1, "key": "pc/door_refused", "measure": "checks_by_host", "seconds": 12} in waste_fn, waste_fn
relevels_fn = fn("sql_relevels", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "measure")
assert relevels_fn == {"carried_reviews": 0, "merged_units": 1, "packet_reviews": 1}, relevels_fn

# 10. work@34 additions: trunk, merge lifecycle, merge_queue view, GitHub check_run, and merge/CI SQL functions.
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
fn_queue = fn("sql_merge_queue", {}, "watch")
assert len(fn_queue) == 1 and fn_queue[0]["pull_request"] == 42 and fn_queue[0]["status"] == "queued", fn_queue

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

gh_host = oid("host", "github")
apply("declare_host", "host-gh", {"host": gh_host, "node": "github-actions", "machine": "hosted"})
apply("record_check_run", "chk-gh-run", {
    "host": gh_host, "command": "rust", "duration_seconds": 100, "lock_wait_seconds": 0,
    "started_at": "2026-11-29T00:02:00Z", "ended_at": "2026-11-29T00:03:40Z",
    "repository": "owner/repo", "pull_request": 42, "head": pr_head_sha,
    "event": "pull_request", "external_id": "gh-run-1", "conclusion": "success",
    "queued_seconds": 5, "run_kind": "run",
}, role="measure")
apply("record_check_run", "chk-gh-job", {
    "host": gh_host, "command": "rust/test", "duration_seconds": 80, "lock_wait_seconds": 0,
    "started_at": "2026-11-29T00:02:00Z", "ended_at": "2026-11-29T00:03:20Z",
    "repository": "owner/repo", "pull_request": 42, "head": pr_head_sha,
    "event": "pull_request", "external_id": "gh-job-1", "conclusion": "success",
    "queued_seconds": 2, "run_kind": "job",
}, role="measure")

merge_flow = fn("sql_merge_flow", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "train")
assert {"count": 1, "key": "landed/machine_merge", "measure": "merges", "seconds": 30} in merge_flow, merge_flow
assert {"count": 1, "key": "within_15_min", "measure": "install_seconds", "seconds": 40} in merge_flow, merge_flow
ci_flow = fn("sql_ci_flow", {"since": "2026-11-29T00:00:00Z", "until": "2026-11-29T01:00:00Z"}, "measure")
assert {"count": 1, "key": "pull_request/success", "measure": "check_seconds", "seconds": 100} in ci_flow, ci_flow
assert {"count": 1, "key": "rust/test", "measure": "job_seconds", "seconds": 80} in ci_flow, ci_flow
assert {"count": 1, "key": "landed_head", "measure": "pull_request_seconds", "seconds": 100} in ci_flow, ci_flow
waste_v34 = fn("sql_waste", {"since": "2026-11-29T00:00:00Z", "until": "2026-11-29T01:00:00Z"}, "measure")
assert {"count": 1, "key": "github", "measure": "checks_by_host", "seconds": 100} in waste_v34, waste_v34
overlap_fn = fn("sql_write_set_overlap", {}, "watch")
assert overlap_fn == [], overlap_fn

# 11. work@35 additions: role-less work functions via grants[0], actions still require a role.
rc_brief, out_brief = ont_raw(["fn", "sql_work_brief"], body={}, role_env=None)
assert rc_brief == 0 and out_brief.get("function") == "sql_work_brief", (rc_brief, out_brief)
brief_roleless = out_brief["answer"]
assert len(brief_roleless) == 1 and brief_roleless[0]["intent_key"] == "rehearsal-v30" and brief_roleless[0]["units_owing_use"] == 0, brief_roleless

cost_roleless = fn("sql_cost_by_role", {}, None)
assert cost_roleless == [{"role": "implementer", "runs": 1, "usd": "2.500000", "messages": 0}], cost_roleless
refused(["fn", "cost"], "invalid_parameter", body={}, role_env=None)
brief_stage = fn("sql_work_brief", {}, "implementer")
assert brief_stage == brief_roleless, brief_stage

if os.geteuid() == 0:
    refused(["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(),
            body={"action_type": "record_request", "request_id": "req-roleless", "agent": "rehearsal", "session": "rehearsal-x", "parameters": req_p})

# 12. work@36 additions: carry_review copies pull_request, family, author_family, runtime and author_run,
#     passes request_merge, and refuses rule_value_unavailable when any of the five fields is absent.
carry_req = created(apply("record_request", "req-carry", dict(req_p, words="Carry fields unit.")), "request")
u_carry = oid("unit", "u-carry")
apply("add_unit", "unit-carry-add", {"unit": u_carry, "lane": "small", "class": "plain", "origin": carry_req,
                                     "objective": "Verify carry_review copies merge fields.",
                                     "repository": "owner/repo", "write_set": ["src/**"],
                                     "acceptance": [{"check": "./check", "kind": "invariant"}],
                                     "implementer": tier, "verifier": tier})
apply("ready_unit", "unit-carry-ready", {"unit": u_carry})
apply("start_unit", "unit-carry-start", {"unit": u_carry}, role="dispatch")
carry_author_run = created(apply("start_run", "carry-author-run-start",
                                 {"unit": u_carry, "role": "implementer", "runtime": "claude",
                                  "model": "fixture-model", "effort": "high"}, role="dispatch"), "run")
apply("close_run", "carry-author-run-close", {"run": carry_author_run, "state": "ok"}, role="dispatch")
carry_h1, carry_h2 = "5" * 40, "6" * 40
apply("record_head", "carry-head-1", {"unit": u_carry, "head": carry_h1, "pull_request": 77,
                                      "writers": ["rehearsal-writer"]}, role="dispatch")
carry_rev_full = created(apply("start_unit_review", "carry-rev-full", {
    "kind": "packet", "repository": "owner/repo", "pull_request": 77, "head": carry_h1,
    "model": "fixture-model", "effort": "high", "prompt": "/tmp/pc.md", "prompt_sha256": "d" * 64,
    "unit": u_carry, "round": 1, "runtime": "codex", "family": "openai",
    "author_run": carry_author_run, "author_family": "anthropic",
}, role="dispatch"), "review")
apply("close_unit_review", "carry-rev-full-close", {
    "review": carry_rev_full, "verdict": "accept", "report": "/tmp/rc.md", "report_sha256": "e" * 64,
    "session": "rehearsal-reviewer", "unit": u_carry,
}, role="dispatch")
carried_rev = created(apply("carry_review", "carry-apply-full", {
    "review": carry_rev_full, "unit": u_carry, "head": carry_h2,
}, role="dispatch"), "review")
carried_obs = ok(["get"], body={"id": carried_rev})["result"]["objects"][0]["observations"][-1]["fields"]
carried_vals = {k: v.get("value") for k, v in carried_obs.items()}
assert carried_vals["pull_request"] == 77, carried_vals
assert carried_vals["family"] == "openai", carried_vals
assert carried_vals["author_family"] == "anthropic", carried_vals
assert carried_vals["runtime"] == "codex", carried_vals
assert carried_vals["author_run"] == carry_author_run, carried_vals
assert carried_vals["carried_from"] == carry_rev_full, carried_vals
assert carried_vals["head"] == carry_h2 and carried_vals["verdict"] == "accept", carried_vals

# The carried review passes request_merge (review_not_accepting and review_same_family).
apply("record_head", "carry-head-2", {"unit": u_carry, "head": carry_h2, "pull_request": 77,
                                      "writers": ["rehearsal-writer"]}, role="dispatch")
apply("accept_unit", "carry-accept-2", {"unit": u_carry, "head": carry_h2}, role="dispatch")
carry_merge = created(apply("request_merge", "carry-mreq", {
    "trunk": trunk_id, "repository": "owner/repo", "pull_request": 77, "head": carry_h2,
    "review": carried_rev, "unit": u_carry, "head_branch": "feat/carry",
    "requested_by": "rehearsal-dispatch",
}, role="dispatch"), "merge")
assert carry_merge["object_type"] == "merge", carry_merge

# Omitting any one of the five copied fields causes the engine to refuse carry_review with rule_value_unavailable.
for idx, missing in enumerate(["pull_request", "family", "author_family", "runtime", "author_run"]):
    start_p = {
        "kind": "packet", "repository": "owner/repo", "pull_request": 77, "head": carry_h1,
        "model": "fixture-model", "effort": "high", "prompt": f"/tmp/pm-{idx}.md", "prompt_sha256": "d" * 64,
        "unit": u_carry, "round": idx + 2, "runtime": "codex", "family": "openai",
        "author_run": carry_author_run, "author_family": "anthropic",
    }
    del start_p[missing]
    rev_missing = created(apply("start_unit_review", f"carry-rev-miss-{idx}", start_p, role="dispatch"), "review")
    apply("close_unit_review", f"carry-rev-miss-close-{idx}", {
        "review": rev_missing, "verdict": "accept", "report": f"/tmp/rm-{idx}.md", "report_sha256": "e" * 64,
        "session": "rehearsal-reviewer", "unit": u_carry,
    }, role="dispatch")
    rc_miss, out_miss = ont_raw(["action", "apply", "--client", "rehearsal"], now=tick(), body={
        "action_type": "carry_review", "request_id": f"carry-miss-{idx}", "agent": "rehearsal",
        "session": "rehearsal-dispatch", "role": "dispatch",
        "parameters": {"review": rev_missing, "unit": u_carry, "head": carry_h2},
    })
    assert rc_miss == 2 and out_miss.get("status") == "refused", (missing, rc_miss, out_miss)
    got_code = out_miss.get("code") or (out_miss.get("result") or {}).get("code")
    got_prop = out_miss.get("property") or (out_miss.get("result") or {}).get("property")
    assert got_code == "rule_value_unavailable" and got_prop == missing, (missing, out_miss)

# 13. work@37 additions: review.same_family_admitted, recorded by start_unit_review and carried by carry_review
#     under its criterion carried_admission_not_on_review; request_merge's review_same_family admits a review of
#     one family that carries the record true.
def admission_review(tag, pr, head, family, author_family, admitted):
    p = {"kind": "packet", "repository": "owner/repo", "pull_request": pr, "head": head,
         "model": "fixture-model", "effort": "high", "prompt": f"/tmp/{tag}.md", "prompt_sha256": "d" * 64, "round": 1}
    if author_family != "dependabot":
        p["intent"] = intent_id
    for name, value in [("family", family), ("author_family", author_family), ("same_family_admitted", admitted)]:
        if value is not None:
            p[name] = value
    rev = created(apply("start_unit_review", f"{tag}-start", p, role="dispatch"), "review")
    apply("close_unit_review", f"{tag}-close", {"review": rev, "verdict": "accept", "report": f"/tmp/{tag}-r.md",
                                                "report_sha256": "e" * 64, "session": "rehearsal-reviewer"}, role="dispatch")
    got = ok(["get"], body={"id": rev})["result"]["objects"][0]["observations"][-1]["fields"]
    assert {k: v.get("value") for k, v in got.items()}.get("same_family_admitted") == admitted, (tag, got)
    return rev


def merge_body(tag, pr, head, rev):
    return {"action_type": "request_merge", "request_id": f"{tag}-mreq", "agent": "rehearsal", "session": "rehearsal-lead",
            "role": "lead", "parameters": {"trunk": trunk_id, "repository": "owner/repo", "pull_request": pr, "head": head,
                                           "review": rev, "head_branch": f"feat/{tag}", "requested_by": "rehearsal-lead"}}


cases = [
    # (family, author_family, same_family_admitted, applied)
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
for i, (family, author_family, admitted, applied) in enumerate(cases):
    tag, pr, head = f"adm-{i}", 300 + i, f"{0xadd000 + i:040x}"
    rev = admission_review(tag, pr, head, family, author_family, admitted)
    if applied:
        made = created(apply("request_merge", f"{tag}-mreq", merge_body(tag, pr, head, rev)["parameters"]), "merge")
        assert made["object_type"] == "merge", (tag, made)
    else:
        refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(),
                body=merge_body(tag, pr, head, rev), failed="review_same_family")

# carry_review: the base's step (no parameter, a review without the record) is applied above (carry-apply-full);
# the parameter true of a review without the record, or with it false, is refused carried_admission_not_on_review.
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="carried_admission_not_on_review",
        body={"action_type": "carry_review", "request_id": "carry-adm-none", "agent": "rehearsal", "session": "rehearsal-dispatch",
              "role": "dispatch", "parameters": {"review": carry_rev_full, "unit": u_carry, "head": carry_h2, "same_family_admitted": True}})

# The parameter true of a review that holds it true is applied; the carried review holds it and passes request_merge.
admit_req = created(apply("record_request", "req-admit", dict(req_p, words="Same-family admission unit.")), "request")
u_admit = oid("unit", "u-admit")
apply("add_unit", "unit-admit-add", {"unit": u_admit, "lane": "small", "class": "plain", "origin": admit_req,
                                     "objective": "Verify carry_review carries same_family_admitted.",
                                     "repository": "owner/repo", "write_set": ["src/**"],
                                     "acceptance": [{"check": "./check", "kind": "invariant"}],
                                     "implementer": tier, "verifier": tier})
apply("ready_unit", "unit-admit-ready", {"unit": u_admit})
apply("start_unit", "unit-admit-start", {"unit": u_admit}, role="dispatch")
admit_run = created(apply("start_run", "admit-run-start", {"unit": u_admit, "role": "implementer", "runtime": "claude",
                                                         "model": "fixture-model", "effort": "high"}, role="dispatch"), "run")
apply("close_run", "admit-run-close", {"run": admit_run, "state": "ok"}, role="dispatch")
admit_h1, admit_h2, admit_h3 = "7" * 40, "8" * 40, "9" * 40
apply("record_head", "admit-head-1", {"unit": u_admit, "head": admit_h1, "pull_request": 78, "writers": ["rehearsal-writer"]}, role="dispatch")


def admit_unit_review(tag, admitted):
    p = {"kind": "packet", "repository": "owner/repo", "pull_request": 78, "head": admit_h1, "model": "fixture-model",
         "effort": "high", "prompt": f"/tmp/{tag}.md", "prompt_sha256": "d" * 64, "unit": u_admit, "round": 1,
         "runtime": "claude", "family": "anthropic", "author_run": admit_run, "author_family": "anthropic"}
    if admitted is not None:
        p["same_family_admitted"] = admitted
    rev = created(apply("start_unit_review", f"{tag}-start", p, role="dispatch"), "review")
    apply("close_unit_review", f"{tag}-close", {"review": rev, "verdict": "accept", "report": f"/tmp/{tag}-r.md",
                                                "report_sha256": "e" * 64, "session": "rehearsal-reviewer", "unit": u_admit}, role="dispatch")
    return rev


admit_false = admit_unit_review("admit-rev-false", False)
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="carried_admission_not_on_review",
        body={"action_type": "carry_review", "request_id": "carry-adm-false", "agent": "rehearsal", "session": "rehearsal-dispatch",
              "role": "dispatch", "parameters": {"review": admit_false, "unit": u_admit, "head": admit_h2, "same_family_admitted": True}})
admit_true = admit_unit_review("admit-rev-true", True)
# Without the parameter the carried review lacks the record, and request_merge refuses it review_same_family.
carried_bare = created(apply("carry_review", "carry-adm-bare", {"review": admit_true, "unit": u_admit, "head": admit_h3}, role="dispatch"), "review")
bare_obs = ok(["get"], body={"id": carried_bare})["result"]["objects"][0]["observations"][-1]["fields"]
assert "same_family_admitted" not in {k for k, v in bare_obs.items() if v.get("value") is not None}, bare_obs
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="review_same_family",
        body={"action_type": "request_merge", "request_id": "admit-mreq-bare", "agent": "rehearsal", "session": "rehearsal-dispatch",
              "role": "dispatch", "parameters": {"trunk": trunk_id, "repository": "owner/repo", "pull_request": 78, "head": admit_h3,
                                                 "review": carried_bare, "head_branch": "feat/admit",
                                                 "requested_by": "rehearsal-dispatch"}})
carried_admit = created(apply("carry_review", "carry-adm-true", {"review": admit_true, "unit": u_admit, "head": admit_h2,
                                                                 "same_family_admitted": True}, role="dispatch"), "review")
admit_obs = ok(["get"], body={"id": carried_admit})["result"]["objects"][0]["observations"][-1]["fields"]
admit_vals = {k: v.get("value") for k, v in admit_obs.items()}
assert admit_vals["same_family_admitted"] is True and admit_vals["carried_from"] == admit_true, admit_vals
assert admit_vals["family"] == admit_vals["author_family"] == "anthropic", admit_vals
apply("record_head", "admit-head-2", {"unit": u_admit, "head": admit_h2, "pull_request": 78, "writers": ["rehearsal-writer"]}, role="dispatch")
apply("accept_unit", "admit-accept-2", {"unit": u_admit, "head": admit_h2}, role="dispatch")
admit_merge = created(apply("request_merge", "admit-mreq", {
    "trunk": trunk_id, "repository": "owner/repo", "pull_request": 78, "head": admit_h2,
    "review": carried_admit, "unit": u_admit, "head_branch": "feat/admit", "requested_by": "rehearsal-dispatch",
}, role="dispatch"), "merge")
assert admit_merge["object_type"] == "merge", admit_merge

# 14. work@38: sql_write_set_overlap reads drafts beside ready, running, accepted and stopped units and names both states;
#     a pair within one intent and a draft with an empty write set stay out.
ov_before = fn("sql_write_set_overlap", {}, "watch")
intent_b = oid("intent", "rehearsal-v38-b")
apply("draft_intent", "ov-intent-b", {"intent": intent_b, "origin": req_id, "outcome": "Second intent for the overlap rehearsal.", "first_user": "Rehearsal."})
apply("add_criterion", "ov-crit-b", {"intent": intent_b, "statement": "The overlap rows name both states.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"})
ov_yes = created(apply("record_request", "req-ov-yes", dict(req_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 5))), "request")
apply("route_request", "route-ov-yes", {"request": ov_yes, "subject": intent_b})
apply("confirm_intent", "ov-confirm-b", {"intent": intent_b, "by": ov_yes})
ov_unit = lambda key, intent, objective, pattern: apply("add_unit", "ov-add-" + key, {
    "unit": oid("unit", "ov-" + key), "lane": "objective", "class": "plain", "intent": intent, "objective": objective, "use": "rehearsal",
    "repository": "owner/repo", "write_set": [pattern],
    "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier})
ov_unit("a", intent_id, "Draft of the first intent.", "rehearsal-overlap/**")
ov_unit("b", intent_b, "Draft of the second intent.", "rehearsal-overlap/page.md")
ov_unit("c", intent_id, "Second draft of the first intent.", "rehearsal-overlap/page.md")
ov_rows = [r for r in fn("sql_write_set_overlap", {}, "watch") if r["pattern"].startswith("rehearsal-overlap/")]
assert len(ov_rows) == 2 and all(r["state"] == "draft" and r["other_state"] == "draft" for r in ov_rows), ov_rows
assert all(r["intent"] != r["other_intent"] for r in ov_rows), ov_rows  # the pair within one intent stays out
assert {r["intent"] for r in ov_rows} | {r["other_intent"] for r in ov_rows} == {"rehearsal-v30", "rehearsal-v38-b"}, ov_rows

# One of the pair becomes ready: its row names that state.
ov_plan = created(apply("start_unit_review", "ov-plan-rev", {"kind": "plan", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                             "prompt": "/tmp/pp.md", "prompt_sha256": "d" * 64, "intent": intent_b, "round": 1}, role="dispatch"), "review")
apply("close_unit_review", "ov-plan-rev-close", {"review": ov_plan, "verdict": "accept", "report": "/tmp/pr.md", "report_sha256": "e" * 64,
                                                 "session": "rehearsal-reviewer"}, role="dispatch")
apply("ready_unit", "ov-ready-b", {"unit": oid("unit", "ov-b"), "intent": intent_b})
ov_rows = [r for r in fn("sql_write_set_overlap", {}, "watch") if r["pattern"].startswith("rehearsal-overlap/")]
ov_states = sorted(tuple(sorted((r["state"], r["other_state"]))) for r in ov_rows)
assert ov_states == [("draft", "ready"), ("draft", "ready")], ov_rows
assert len(fn("sql_write_set_overlap", {}, "watch")) == len(ov_before) + 2, ov_rows

# Rows of one pair come in the order of the pattern, whatever order the write sets list them in.
for key, intent in (("d", intent_id), ("e", intent_b)):
    apply("add_unit", "ov-add-" + key, {
        "unit": oid("unit", "ov-" + key), "lane": "objective", "class": "plain", "intent": intent, "use": "rehearsal",
        "objective": "Two patterns, listed out of order.", "repository": "owner/repo",
        "write_set": ["rehearsal-order/b.md", "rehearsal-order/a.md"],
        "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier})
ov_order = [r["pattern"] for r in fn("sql_write_set_overlap", {}, "watch") if r["pattern"].startswith("rehearsal-order/")]
assert ov_order == ["rehearsal-order/a.md", "rehearsal-order/b.md"], ov_order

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

# 16. work@40: ready_unit asks no plan review and a page review only of a unit without a repository. A contract
# unit of an intent with no plan review, with a repository and no page review, is made ready; a contract unit
# without a repository and no page review is refused page_not_reviewed.
intent_c = oid("intent", "rehearsal-v40")
apply("draft_intent", "nl-intent", {"intent": intent_c, "origin": req_id, "outcome": "Third intent for the v40 rehearsal.", "first_user": "Rehearsal."})
apply("add_criterion", "nl-crit", {"intent": intent_c, "statement": "Units start without a look.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"})
nl_yes = created(apply("record_request", "req-nl-yes", dict(req_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 5))), "request")
apply("route_request", "route-nl-yes", {"request": nl_yes, "subject": intent_c})
apply("confirm_intent", "nl-confirm", {"intent": intent_c, "by": nl_yes})
nl_unit = lambda key, extra: apply("add_unit", "nl-add-" + key, dict({
    "unit": oid("unit", "nl-" + key), "lane": "objective", "class": "contract", "intent": intent_c, "use": "rehearsal",
    "objective": "A contract unit with no look.", "write_set": ["rehearsal-nolook/" + key + ".md"],
    "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier}, **extra))
nl_unit("repo", {"repository": "owner/repo"})
nl_unit("host", {})
apply("ready_unit", "nl-ready-repo", {"unit": oid("unit", "nl-repo"), "intent": intent_c})
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="page_not_reviewed",
        body={"action_type": "ready_unit", "request_id": "nl-ready-host", "agent": "rehearsal", "session": "rehearsal-lead",
              "role": "lead", "parameters": {"unit": oid("unit", "nl-host"), "intent": intent_c}})

# 17. work@41: sql_units_owing_use leaves out a unit whose intent is met or retired, and keeps a unit without an
# intent or whose intent is not in the store.
def owing_intent(key):
    i = oid("intent", key)
    apply("draft_intent", key + "-draft", {"intent": i, "origin": req_id, "outcome": "An intent of the v41 rehearsal.", "first_user": "Rehearsal."})
    crit = created(apply("add_criterion", key + "-crit", {"intent": i, "statement": "Its unit was used.", "check": "bash ontology/rehearsal.sh /usr/local/bin/ont"}), "criterion")
    yes = created(apply("record_request", key + "-yes", dict(req_p, kind="answer", words="Confirmed.", said_at=utc(NOW + 6))), "request")
    apply("route_request", key + "-route", {"request": yes, "subject": i})
    apply("confirm_intent", key + "-confirm", {"intent": i, "by": yes})
    return i, crit


def merged_owing(key, intent=None, absent=None):
    u = oid("unit", key)
    p = {"unit": u, "lane": "objective" if intent else "small", "class": "plain", "objective": "A unit that owes a use.",
         "use": "Run the v41 rehearsal.", "repository": "owner/repo", "write_set": ["src/**"],
         "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier}
    of = {"intent": intent} if intent else {}
    p.update(of)
    if intent is None:
        p["origin"] = created(apply("record_request", key + "-req", dict(req_p, words="Owing unit " + key + ".")), "request")
        if absent:
            p["intent"] = absent
    apply("add_unit", key + "-add", p)
    apply("ready_unit", key + "-ready", dict({"unit": u}, **of))
    apply("start_unit", key + "-start", dict({"unit": u}, **of), role="dispatch")
    apply("record_head", key + "-head", {"unit": u, "head": head_sha, "writers": ["rehearsal-writer"]}, role="dispatch")
    rev = created(apply("start_unit_review", key + "-rev", {"kind": "packet", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                            "prompt": "/tmp/" + key + ".md", "prompt_sha256": "d" * 64, "unit": u, "round": 1}, role="dispatch"), "review")
    apply("close_unit_review", key + "-rev-close", {"review": rev, "verdict": "accept", "report": "/tmp/" + key + "-r.md", "report_sha256": "e" * 64,
                                                    "session": "rehearsal-reviewer", "unit": u}, role="dispatch")
    apply("accept_unit", key + "-acc", {"unit": u, "head": head_sha}, role="dispatch")
    apply("merge_unit", key + "-merge", dict({"unit": u, "head": head_sha, "merged_commit": head_sha}, **of), role="dispatch")


def owing():
    rows = fn("sql_units_owing_use", {}, "watch")
    assert rows == sorted(rows, key=lambda r: (r["ended_at"], r["unit_key"])), rows
    return {r["unit_key"]: r["intent_key"] for r in rows}


intent_met, crit_met = owing_intent("rehearsal-v41-met")
intent_ret, _ = owing_intent("rehearsal-v41-retired")
merged_owing("ow-met", intent_met)
merged_owing("ow-retired", intent_ret)
merged_owing("ow-none")
merged_owing("ow-absent", absent=oid("intent", "rehearsal-v41-absent"))
ow = owing()
assert ow.get("ow-met") == "rehearsal-v41-met" and ow.get("ow-retired") == "rehearsal-v41-retired", ow
assert ow.get("ow-none") == "" and ow.get("ow-absent") == "rehearsal-v41-absent", ow
apply("check_criterion", "ow-met-check", {"criterion": crit_met, "state": "pass", "evidence": "Rehearsal."})
apply("close_intent", "ow-met-close", {"intent": intent_met, "reason": "Met in the rehearsal."})
apply("retire_intent", "ow-retired-retire", {"intent": intent_ret, "reason": "Retired in the rehearsal."})
ow_after = owing()
assert "ow-met" not in ow_after and "ow-retired" not in ow_after, ow_after
assert ow_after == {k: v for k, v in ow.items() if k not in ("ow-met", "ow-retired")}, (ow, ow_after)

# 18. work@42: waves, questions, decisions and repositories, their actions and the three SQL functions; the
# optional intent.priority and credit_pool pacing and floors.
def fields(id_):
    head = ok(["get"], body={"id": id_})["result"]["objects"][0]["observations"][-1]["fields"]
    return {k: v.get("value") for k, v in head.items()}


def lead_refused(action, rid, params, failed):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed=failed,
            body={"action_type": action, "request_id": rid, "agent": "rehearsal", "session": "rehearsal-lead",
                  "role": "lead", "parameters": params})


intent_w, _ = owing_intent("rehearsal-v42")
wave = oid("wave", "rehearsal-3a")
open_p = {"wave": wave, "intent": intent_w, "number": 3, "priority": 1, "design_path": "docs/designs/rehearsal.md",
          "design_heading": "Wave 3a", "design_digest": "a" * 64, "limits": "Three units, one hour.", "by": req_id}


# The handover of a wave that open_wave takes from version 50 (section 26); open_p alone opens a wave on version 47.
def handover(key, paths, mode="standing", line="platform"):
    return {"selector": key, "mode": mode, "line": line, "close_bar": "Every unit merged and used.", "stop_condition": "Two failed rounds.",
            "baseline": "none: a rehearsal.", "write_paths": list(paths), "first_units": [key + "-u1"]}


apply("open_wave", "w-open", dict(open_p, **handover("rehearsal-3a", ["src/w3a/**"])))
lead_refused("open_wave", "w-open-again", dict(open_p, **handover("rehearsal-3a", ["src/w3a/**"])), "wave_exists")
assert fields(wave)["state"] == "planned", fields(wave)
order = created(apply("record_request", "w-order", dict(req_p, words="Lead wave 3a.")), "request")
apply("take_wave", "w-take", {"wave": wave, "intent": intent_w, "session": "rehearsal-lead", "lease_until": utc(NOW + 3600), "by": order})
lead_refused("take_wave", "w-take-other", {"wave": wave, "intent": intent_w, "session": "another-lead",
                                           "lease_until": utc(NOW + 7200), "by": order}, "leased_to_another")
lead_refused("take_wave", "w-take-past", {"wave": wave, "intent": intent_w, "session": "rehearsal-lead",
                                          "lease_until": utc(NOW - 60), "by": order}, "lease_not_ahead")
assert fields(intent_w)["lead_session"] == "rehearsal-lead" and fields(wave)["state"] == "running"

# Units of the wave are read by wave_ref, or without one by the integer wave and the intent.
apply("add_unit", "w-unit", {"unit": oid("unit", "w-u1"), "lane": "objective", "class": "plain", "intent": intent_w, "use": "rehearsal",
                             "objective": "A unit of wave 3a.", "wave": 3})
apply("add_unit", "w-unit-other", {"unit": oid("unit", "w-u2"), "lane": "objective", "class": "plain", "intent": intent_w, "use": "rehearsal",
                                   "objective": "A unit of another wave.", "wave": 4})

q_user, q_lead, q_gone, q_parked = oid("question", "w-q-user"), oid("question", "w-q-lead"), oid("question", "w-q-gone"), oid("question", "w-q-parked-ok")
apply("ask_question", "w-ask-user", {"question": q_user, "intent": intent_w, "wave": wave, "from": "rehearsal-lead", "to": "user",
                                     "class": "decision", "text": "Ship wave 3a today?", "default_answer": "No.", "due_at": utc(NOW + 600)})
apply("ask_question", "w-ask-lead", {"question": q_lead, "wave": wave, "unit": oid("unit", "w-u1"), "from": "rehearsal-lead",
                                     "to": "design_lead", "class": "clarification", "text": "Which heading binds?"})
apply("ask_question", "w-ask-gone", {"question": q_gone, "wave": wave, "from": "rehearsal-lead", "to": "design_lead", "class": "clarification",
                                     "text": "Lift the hold?"})
apply("ask_question", "w-ask-parked-ok", {"question": q_parked, "wave": wave, "from": "rehearsal-lead", "to": "user", "class": "parked_act",
                                          "text": "Lift the hold?", "command": "ap unit run w-u1", "readback": "ap status", "undo": "ap unit defer w-u1"})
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

apply("record_decision", "w-decide", {"decision": oid("decision", "w-d1"), "wave": wave, "unit": oid("unit", "w-u1"),
                                      "kind": "choice_where_silent", "statement": "Take the second heading.",
                                      "reason": "The design Lead answered.", "basis": "question w-q-lead", "session": "rehearsal-lead"})
apply("set_hold", "w-hold", {"subject": wave, "effect": "dispatch", "until": "the answer"})
apply("upsert_repository", "w-repo", {"repository": oid("repository", "owner/repo"), "name": "owner/repo",
                                      "generated_paths": ["content/SHA256SUMS"], "shared_doc_paths": ["ontology/README.md"]})
assert fields(oid("repository", "owner/repo"))["generated_paths"] == ["content/SHA256SUMS"]

brief = fn("sql_wave_brief", {"wave": "rehearsal-3a"}, None)
assert len(brief) == 1, brief
b = brief[0]
assert (b["intent_key"], b["number"], b["state"], b["lead_session"]) == ("rehearsal-v42", 3, "running", "rehearsal-lead"), b
assert (b["units"], b["units_open"], b["units_merged"], b["open_questions"], b["decisions"], b["active_holds"]) == (1, 1, 0, 0, 1, 1), b
assert fn("sql_wave_brief", {"wave": "absent"}, "dispatch") == []

apply("block_wave", "w-block", {"wave": wave, "reason": "Waits for the hold."})
lead_refused("block_wave", "w-block-again", {"wave": wave, "reason": "Again."}, "wave_not_live")
apply("close_wave", "w-close", {"wave": wave, "reason": "Wave 3a ended."})
lead_refused("close_wave", "w-close-again", {"wave": wave, "reason": "Again."}, "wave_done")
lead_refused("take_wave", "w-take-done", {"wave": wave, "intent": intent_w, "session": "rehearsal-lead",
                                          "lease_until": utc(NOW + 3600), "by": order}, "wave_done")
w = fields(wave)
assert w["state"] == "done" and w["lead_lease_until"] == w["ended_at"] and w["end_reason"] == "Wave 3a ended.", w
result = fn("sql_wave_result", {"wave": "rehearsal-3a"}, None)
assert [r["kind"] for r in result] == ["decision", "question", "question", "question", "question", "unit", "wave"], result
assert {r["key"] for r in result} == {"w-d1", "w-q-user", "w-q-parked-ok", "w-q-lead", "w-q-gone", "w-u1", "rehearsal-3a"}, result
assert next(r for r in result if r["kind"] == "wave")["state"] == "done", result

# The additive properties: intent.priority by amend_intent_metadata, credit_pool pacing and floors by upsert_credit_pool.
apply("amend_intent_metadata", "w-priority", {"intent": intent_w, "priority": 2})
assert fields(intent_w)["priority"] == 2
apply("upsert_credit_pool", "w-pool", {"credit_pool": oid("credit_pool", "rehearsal-v42"), "provider": "provider-v42",
                                       "pool_kind": "rolling_5h", "priority": 9, "soft_used_pct": 70, "hard_used_pct": 90,
                                       "reserve_floor_pct": 10, "budget_floor_usd_micros": 5000000}, role="watch")
pool = fields(oid("credit_pool", "rehearsal-v42"))
assert (pool["soft_used_pct"], pool["hard_used_pct"], pool["reserve_floor_pct"], pool["budget_floor_usd_micros"]) == (70, 90, 10, 5000000), pool

# 19. work@43: sql_next_units answers every ready unit with a repository in queue order, start_now or wait with its
# first constraint and blocker: a hold on the unit or its wave, a dependency not merged, a write set met by a running
# unit or by an older ready unit (not on a shared or generated path of the repository), a pool past its hard or soft
# threshold.
REPO_N = "owner/next"
apply("upsert_repository", "n-repo", {"repository": oid("repository", REPO_N), "name": REPO_N,
                                      "generated_paths": ["gen/SUMS"], "shared_doc_paths": ["docs/**"]})
intent_n, _ = owing_intent("rehearsal-v43")
intent_m, _ = owing_intent("rehearsal-v43-plain")
apply("amend_intent_metadata", "n-priority", {"intent": intent_n, "priority": 2})
for number, priority in ((5, 1), (6, 3)):
    apply("open_wave", "n-wave-%d" % number, {"wave": oid("wave", "rehearsal-n%d" % number), "intent": intent_n, "number": number,
                                              "priority": priority, "design_path": "docs/designs/rehearsal.md",
                                              "design_heading": "Wave n%d" % number, "design_digest": "a" * 64,
                                              "limits": "Rehearsal.", "by": req_id,
                                              **handover("rehearsal-n%d" % number, ["src/n%d/**" % number])})


def next_unit(key, write_set, intent=intent_n, runtime="rt-next", ready=True, **extra):
    u = oid("unit", key)
    apply("add_unit", key + "-add", dict({"unit": u, "lane": "objective", "class": "plain", "intent": intent, "use": "rehearsal",
                                          "objective": "A unit of the v43 queue.", "repository": REPO_N, "write_set": write_set,
                                          "acceptance": [{"check": "./check", "kind": "invariant"}],
                                          "implementer": dict(tier, runtime=runtime), "verifier": dict(tier, runtime=runtime)}, **extra))
    if ready:
        apply("ready_unit", key + "-ready", {"unit": u, "intent": intent})
    return u


run_n = next_unit("n-run", ["src/run/**"])
apply("start_unit", "n-run-start", {"unit": run_n, "intent": intent_n}, role="dispatch")
next_unit("n-b", ["lib/**", "docs/guide.md", "gen/SUMS"])
next_unit("n-a", ["src/run/x.rs"], wave=5)
next_unit("n-c", ["lib/c.rs"], intent=intent_m)
next_unit("n-d", ["docs/guide.md", "gen/SUMS"], intent=intent_m)
next_unit("n-e", ["dep/**"], intent=intent_m, depends_on=[run_n])
held_n = next_unit("n-f", ["f/**"], intent=intent_m)
hold_unit = created(apply("set_hold", "n-hold-unit", {"subject": held_n, "effect": "dispatch", "until": "the answer"}), "hold")
next_unit("n-i", ["i/**"], wave=6)
hold_wave = created(apply("set_hold", "n-hold-wave", {"subject": oid("wave", "rehearsal-n6"), "effect": "dispatch", "until": "the answer"}), "hold")
next_unit("n-k", ["f/k.rs"], intent=intent_m)
apply("upsert_credit_pool", "n-pool-hard", {"credit_pool": oid("credit_pool", "rehearsal-v43-hard"), "provider": "rt-hard",
                                            "pool_kind": "rolling_5h", "priority": 9, "remaining_pct": 5, "soft_used_pct": 70,
                                            "hard_used_pct": 90}, role="watch")
apply("upsert_credit_pool", "n-pool-soft", {"credit_pool": oid("credit_pool", "rehearsal-v43-soft"), "provider": "rt-soft",
                                            "pool_kind": "rolling_5h", "priority": 9, "remaining_pct": 25, "soft_used_pct": 70,
                                            "hard_used_pct": 90}, role="watch")
next_unit("n-g", ["g/**"], intent=intent_m, runtime="rt-hard")
next_unit("n-h", ["h/**"], intent=intent_m, runtime="rt-soft")
next_unit("n-s", ["s/**"], runtime="rt-soft", wave=5)


def next_units(role):
    rows = fn("sql_next_units", {}, role)
    assert [r["queue_pos"] for r in rows] == list(range(1, len(rows) + 1)), rows
    assert rows == sorted(rows, key=lambda r: (r["priority"], r["ready_at"], r["unit"])), rows
    assert all(r["repository"] and (r["decision"] == "start_now") == (r["constraint"] == "" == r["blocker"]) for r in rows), rows
    return {r["unit"]: r for r in rows if r["repository"] == REPO_N}


nu = next_units(None)
for role in ("lead", "dispatch", "watch"):
    assert next_units(role) == nu
assert "n-run" not in nu, nu
order = [k for k in nu]
assert order == ["n-a", "n-s", "n-b", "n-i", "n-c", "n-d", "n-e", "n-f", "n-k", "n-g", "n-h"], order
got = {k: (r["decision"], r["constraint"], r["blocker"]) for k, r in nu.items()}
assert got == {
    "n-a": ("wait", "write_set_overlap", "n-run"),
    "n-b": ("start_now", "", ""),
    "n-s": ("start_now", "", ""),
    "n-i": ("wait", "held", hold_wave["native_key"]),
    "n-c": ("wait", "write_set_wait", "n-b"),
    "n-d": ("start_now", "", ""),
    "n-e": ("wait", "dependency_not_merged", "n-run"),
    "n-f": ("wait", "held", hold_unit["native_key"]),
    "n-k": ("wait", "write_set_wait", "n-f"),
    "n-g": ("wait", "pool_hard", "rehearsal-v43-hard"),
    "n-h": ("wait", "pool_soft", "rehearsal-v43-soft"),
}, got
assert nu["n-s"]["priority"] == 1, nu  # a soft threshold does not hold a unit of priority 1
assert (nu["n-a"]["wave"], nu["n-a"]["priority"], nu["n-i"]["wave"], nu["n-i"]["priority"]) == ("rehearsal-n5", 1, "rehearsal-n6", 3), nu
assert (nu["n-b"]["wave"], nu["n-b"]["priority"], nu["n-b"]["intent"], nu["n-c"]["priority"]) == ("", 2, "rehearsal-v43", 99), nu
assert nu["n-c"]["ready_at"] > nu["n-b"]["ready_at"], nu
lift_n = created(apply("record_request", "n-lift-req", dict(req_p, words="Lift the v43 hold.", record="/tmp/rehearsal.jsonl", said_at=utc(NOW + 5))), "request")
word_n = created(apply("grant_owner_word", "n-lift-word", {"request": lift_n, "act_class": "hold_lift", "hold": hold_unit}), "owner_word")
apply("lift_hold", "n-lift-unit", {"hold": hold_unit, "reason": "Answered.", "owner_word": word_n})
after = next_units("watch")
assert (after["n-f"]["decision"], after["n-k"]["constraint"], after["n-k"]["blocker"]) == ("start_now", "write_set_wait", "n-f"), after

# The schema of version 49: this file less the members of version 50 (section 26), held to the bytes
# ontology/README.md pins for version 49. Section 25 installs it.
ADDED_50 = ("sql_handover_bytes", "sql_list_size", "sql_list_widest", "sql_wave_cap_room", "sql_wave_key", "sql_wave_paths_overlap")
HANDOVER_50 = ("selector", "mode", "line", "close_bar", "stop_condition", "baseline", "write_paths", "first_units")
CAPS_50 = ("wave_over_cap", "wave_paths_overlap")
CODES_50 = {"record_decision": ("wave_or_intent", "intent_unknown", "kind_not_for_design_lead"),
            "open_wave": ("selector_differs", "mode_disagrees_plan", "write_paths_too_many", "write_path_too_long",
                          "first_units_too_many", "first_unit_too_long", "handover_too_large") + CAPS_50,
            "ready_unit": CAPS_50, "resume_unit": CAPS_50, "reopen_unit": CAPS_50}


def before_50(s):
    b = json.loads(json.dumps(s))
    b["version"] = 49
    for name in ("wave_mode", "wave_line", "wave_selector"):
        del b["value_types"][name]
    for name in HANDOVER_50:
        del b["object_types"]["wave"]["properties"][name]
        del b["action_types"]["open_wave"]["parameters"][name]
        del b["action_types"]["open_wave"]["rules"][0]["set"][name]
    dp = b["object_types"]["decision"]["properties"]
    del dp["intent"]
    dp["wave"].update(required=True, description="The wave the decision was made in.")
    rd = b["action_types"]["record_decision"]
    rd["description"] = "Record one decision of a wave, with its kind, reason and basis, by the deciding session."
    rd["parameters"]["wave"]["required"] = True
    del rd["parameters"]["intent"]
    del rd["rules"][0]["set"]["intent"]
    b["action_types"]["open_wave"]["description"] = ("Open a wave of an intent: its number, priority, design section and digest, "
                                                     "and limits, by a current request; the wave starts planned.")
    for name, codes in CODES_50.items():
        crit = b["action_types"][name]["submission_criteria"]
        crit[:] = [c for c in crit if c["code"] not in codes]
    rd["submission_criteria"] = [{"code": "wave_unknown", "message": "Name an existing wave.", "all": [{"exists": "$wave"}]}
                                 if c["code"] == "wave_unknown" else c for c in rd["submission_criteria"]]
    for name in ADDED_50:
        del b["functions"][name]
    b["grants"] = [g for g in b["grants"] if g.get("role") != "design_lead"]
    for g in b["grants"]:
        if "functions" in g:
            g["functions"] = [n for n in g["functions"] if n not in ADDED_50]
    return b


ADDED_51 = ("sql_design_amendments", "sql_design_depth", "sql_design_depth_level",
            "sql_design_forest", "sql_design_ledger", "sql_first_units_valid")
DEC_FIELDS_51 = ("depth", "proposed_depth", "request", "depth_intents", "depth_paths", "depth_method")
RD_CODES_51 = ("depth_incomplete", "depth_not_proposed", "depth_request_not_owners",
               "depth_request_not_routed_here", "depth_fields_without_kind")


def before_51(s):
    b = json.loads(json.dumps(s))
    b["version"] = 50
    del b["value_types"]["depth_tier"]
    b["value_types"]["decision_kind"]["enum"] = [k for k in b["value_types"]["decision_kind"]["enum"] if k != "depth"]
    for name in DEC_FIELDS_51:
        del b["object_types"]["decision"]["properties"][name]
        del b["action_types"]["record_decision"]["parameters"][name]
        del b["action_types"]["record_decision"]["rules"][0]["set"][name]
    rd_crit = b["action_types"]["record_decision"]["submission_criteria"]
    rd_crit[:] = [c for c in rd_crit if c["code"] not in RD_CODES_51]
    ow_crit = b["action_types"]["open_wave"]["submission_criteria"]
    ow_crit[:] = [c for c in ow_crit if c["code"] != "first_unit_form"]
    del b["views"]["wave_handover"]
    for name in ADDED_51:
        del b["functions"][name]
    for g in b["grants"]:
        if "functions" in g:
            g["functions"] = [n for n in g["functions"] if n not in ADDED_51]
    return b


ADDED_52 = ("sql_pass_outcome_of", "sql_service_health")
TYPES_52 = ("pass_outcome", "member_result", "service_unit")


def before_52(s):
    b = json.loads(json.dumps(s))
    b["version"] = 51
    for name in TYPES_52:
        del b["value_types"][name]
    del b["object_types"]["service_pass"]
    del b["link_types"]["service_pass_host"]
    del b["action_types"]["record_service_pass"]
    for name in ADDED_52:
        del b["functions"][name]
    for g in b["grants"]:
        if "read" in g:
            g["read"] = [n for n in g["read"] if n != "service_pass"]
        if "derive" in g:
            g["derive"] = [n for n in g["derive"] if n != "service_pass"]
        if "actions" in g:
            g["actions"] = [n for n in g["actions"] if n != "record_service_pass"]
        if "functions" in g:
            g["functions"] = [n for n in g["functions"] if n not in ADDED_52]
    return b


def before_53(s):
    b = json.loads(json.dumps(s))
    b["version"] = 52
    b["grants"] = [g for g in b["grants"] if g.get("role") != "rule"]
    for g in b["grants"]:
        if g.get("role") == "dispatch":
            g["functions"] = [n for n in g["functions"] if n != "sql_service_health"]
    return b


def before_54(s):
    b = json.loads(json.dumps(s))
    b["version"] = 53
    for c in b["action_types"]["start_unit_review"]["submission_criteria"]:
        if c["code"] == "subject_required":
            c["message"] = "A review of kind page names its unit, one of kind plan its intent."
            c["none"] = c["none"][:2]
    for c in b["action_types"]["close_unit_review"]["submission_criteria"]:
        if c["code"] == "session_required":
            c["message"] = "A review of a unit names the session that closes it."
            c["none"] = [{"all": [{"present": "$unit"}, {"none": [{"present": "$session"}]}]}]
    b["object_types"]["run"]["properties"].pop("trace_id", None)
    b["action_types"]["start_run"]["parameters"].pop("trace_id", None)
    b["action_types"]["start_run"]["rules"][0]["set"].pop("trace_id", None)
    for k in ("effort", "settled_usd_micros", "trace_id"):
        b["action_types"]["record_session"]["parameters"].pop(k, None)
        b["action_types"]["record_session"]["rules"][0]["set"].pop(k, None)
    for k in ("effort", "settled_usd_micros"):
        b["action_types"]["extend_session"]["parameters"].pop(k, None)
        b["action_types"]["extend_session"]["rules"][0]["set"].pop(k, None)
    sql = b["functions"]["sql_cost_by_role"]["sql"]
    b["functions"]["sql_cost_by_role"]["sql"] = sql.replace(">= substr(:since, 1, 10))", ">= :since)").replace("<= substr(:until, 1, 10))", "<= :until)")
    return b


def before_55(s):
    b = json.loads(json.dumps(s))
    b["version"] = 54
    for vt in ("request_lane", "wave_constraint_state", "automation_rule_mode"):
        b["value_types"].pop(vt, None)
    b["object_types"]["request"]["properties"].pop("lane", None)
    for act_name in ("record_request", "route_request"):
        b["action_types"][act_name]["parameters"].pop("lane", None)
        b["action_types"][act_name]["rules"][0]["set"].pop("lane", None)
    for prop in ("partition_key", "constraint_state"):
        b["object_types"]["wave"]["properties"].pop(prop, None)
        for act_name in ("open_wave", "take_wave", "block_wave"):
            b["action_types"][act_name]["parameters"].pop(prop, None)
            b["action_types"][act_name]["rules"][0]["set"].pop(prop, None)
    for prop in ("depends_on_rule", "partition_key", "paused_reason", "auto_paused_at", "mode"):
        b["object_types"]["automation_rule"]["properties"].pop(prop, None)
        b["action_types"]["upsert_automation_rule"]["parameters"].pop(prop, None)
        b["action_types"]["upsert_automation_rule"]["rules"][0]["set"].pop(prop, None)
    b["action_types"]["upsert_automation_rule"]["description"] = "Create or update a declarative Palantir Automate rule."
    b["action_types"]["upsert_automation_rule"]["submission_criteria"] = []
    for prop in ("duration_seconds", "deliver_wait_seconds", "build_seconds"):
        b["object_types"]["install"]["properties"].pop(prop, None)
        b["action_types"]["close_install"]["parameters"].pop(prop, None)
        b["action_types"]["close_install"]["rules"][0]["set"].pop(prop, None)
    b["action_types"]["close_install"]["submission_criteria"] = [
        c for c in b["action_types"]["close_install"]["submission_criteria"] if c["code"] != "duration_negative"
    ]
    b["action_types"]["withdraw_question"]["submission_criteria"] = [
        c for c in b["action_types"]["withdraw_question"]["submission_criteria"] if c["code"] != "user_question_cannot_be_withdrawn"
    ]
    for fn_name in ("sql_forest_brief", "sql_orchestrator_queue"):
        b["functions"].pop(fn_name, None)
        for g in b["grants"]:
            g["functions"] = [n for n in g["functions"] if n != fn_name]
    return b


def before_56(s):
    b = json.loads(json.dumps(s))
    b["version"] = 55
    for vt in ("daily_cap_pct_val", "suppression_scope", "suppression_status", "archive_state", "archive_class_kind", "md5_hex"):
        b["value_types"].pop(vt, None)
    b["object_types"]["credit_pool"]["properties"].pop("daily_cap_pct", None)
    b["action_types"]["upsert_credit_pool"]["parameters"].pop("daily_cap_pct", None)
    b["action_types"]["upsert_credit_pool"]["rules"][0]["set"].pop("daily_cap_pct", None)
    b["action_types"]["upsert_credit_pool"]["submission_criteria"] = []
    for ot in ("suppression", "offload_archive"):
        b["object_types"].pop(ot, None)
    for act in ("set_suppression", "end_suppression", "import_offload_archive", "record_offload_archive", "prune_offload_archive", "close_offload_archive"):
        b["action_types"].pop(act, None)
    for fn_name in ("sql_active_suppressions", "sql_archives_pending_prune", "sql_pace", "sql_pool_daily_share"):
        b["functions"].pop(fn_name, None)
    b["functions"]["sql_next_units"]["description"] = "Every ready unit with a repository in queue order (priority of its wave, else intent, else 99; ready_at; key): start_now, or wait with the first constraint (held, dependency, write-set overlap, older ready unit, pool) and its blocker (version 43)."
    nu_old = 'SELECT q.unit AS unit, q.intent AS intent, q.wave AS wave, q.repository AS repository, q.priority AS priority, q.ready_at AS ready_at, CASE WHEN q.hold_key IS NOT NULL OR q.dep_key IS NOT NULL OR q.active_key IS NOT NULL OR q.older_key IS NOT NULL OR q.hard_key IS NOT NULL OR q.soft_key IS NOT NULL AND q.priority > 1 THEN \'wait\' ELSE \'start_now\' END AS decision, CASE WHEN q.hold_key IS NOT NULL THEN \'held\' WHEN q.dep_key IS NOT NULL THEN \'dependency_not_merged\' WHEN q.active_key IS NOT NULL THEN \'write_set_overlap\' WHEN q.older_key IS NOT NULL THEN \'write_set_wait\' WHEN q.hard_key IS NOT NULL THEN \'pool_hard\' WHEN q.soft_key IS NOT NULL AND q.priority > 1 THEN \'pool_soft\' ELSE \'\' END AS "constraint", CASE WHEN q.hold_key IS NOT NULL THEN q.hold_key WHEN q.dep_key IS NOT NULL THEN q.dep_key WHEN q.active_key IS NOT NULL THEN q.active_key WHEN q.older_key IS NOT NULL THEN q.older_key WHEN q.hard_key IS NOT NULL THEN q.hard_key WHEN q.soft_key IS NOT NULL AND q.priority > 1 THEN q.soft_key ELSE \'\' END AS blocker, q.queue_pos AS queue_pos FROM (SELECT a.*, (SELECT h._key FROM object_hold AS h WHERE h.status = \'active\' AND (json_extract(h.unit, \'$.native_key\') = a.unit OR (json_extract(h.subject, \'$.object_type\') = \'unit\' AND json_extract(h.subject, \'$.native_key\') = a.unit) OR (a.intent <> \'\' AND (json_extract(h.intent, \'$.native_key\') = a.intent OR (json_extract(h.subject, \'$.object_type\') = \'intent\' AND json_extract(h.subject, \'$.native_key\') = a.intent))) OR (a.wave <> \'\' AND json_extract(h.subject, \'$.object_type\') = \'wave\' AND json_extract(h.subject, \'$.native_key\') = a.wave)) ORDER BY h._key ASC LIMIT 1) AS hold_key, 1 + (SELECT count(*) FROM object_unit AS o WHERE o.state = \'ready\' AND coalesce(o.repository, \'\') <> \'\' AND (coalesce((SELECT w.priority FROM object_wave AS w WHERE (json_extract(o.wave_ref, \'$.native_key\') = w._key OR (o.wave_ref IS NULL AND o.wave = w.number AND json_extract(w.intent, \'$.native_key\') = json_extract(o.intent, \'$.native_key\'))) ORDER BY w._key ASC LIMIT 1), (SELECT i.priority FROM object_intent AS i WHERE i._key = json_extract(o.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1), 99), coalesce(o.ready_at, \'\'), o._key) < (a.priority, a.ready_at, a.unit)) AS queue_pos FROM (SELECT u._key AS unit, coalesce(json_extract(u.intent, \'$.native_key\'), \'\') AS intent, coalesce((SELECT w._key FROM object_wave AS w WHERE (json_extract(u.wave_ref, \'$.native_key\') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(w.intent, \'$.native_key\') = json_extract(u.intent, \'$.native_key\'))) ORDER BY w._key ASC LIMIT 1), \'\') AS wave, u.repository AS repository, coalesce((SELECT w.priority FROM object_wave AS w WHERE (json_extract(u.wave_ref, \'$.native_key\') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(w.intent, \'$.native_key\') = json_extract(u.intent, \'$.native_key\'))) ORDER BY w._key ASC LIMIT 1), (SELECT i.priority FROM object_intent AS i WHERE i._key = json_extract(u.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1), 99) AS priority, coalesce(u.ready_at, \'\') AS ready_at, (SELECT json_extract(d.value, \'$.native_key\') FROM json_each(u.depends_on) AS d WHERE NOT EXISTS (SELECT 1 FROM object_unit AS du WHERE du._key = json_extract(d.value, \'$.native_key\') AND du.state IN (\'merged\', \'done\')) ORDER BY d.key ASC LIMIT 1) AS dep_key, (SELECT b._key FROM object_unit AS b JOIN json_each(b.write_set) AS y JOIN json_each(u.write_set) AS x WHERE b._key <> u._key AND b.state IN (\'running\', \'accepted\', \'stopped\') AND coalesce(b.repository, \'\') = u.repository AND (x.value = y.value OR (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) OR (y.value LIKE \'%/**\' AND substr(x.value, 1, length(y.value) - 2) = substr(y.value, 1, length(y.value) - 2))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.shared_doc_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.generated_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) ORDER BY b._key ASC LIMIT 1) AS active_key, (SELECT b._key FROM object_unit AS b JOIN json_each(b.write_set) AS y JOIN json_each(u.write_set) AS x WHERE b._key <> u._key AND b.state = \'ready\' AND coalesce(b.repository, \'\') = u.repository AND (x.value = y.value OR (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) OR (y.value LIKE \'%/**\' AND substr(x.value, 1, length(y.value) - 2) = substr(y.value, 1, length(y.value) - 2))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.shared_doc_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.generated_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) AND (coalesce(b.ready_at, \'\'), b._key) < (coalesce(u.ready_at, \'\'), u._key) ORDER BY coalesce(b.ready_at, \'\') ASC, b._key ASC LIMIT 1) AS older_key, (SELECT p._key FROM object_credit_pool AS p WHERE p.provider <> \'\' AND p.provider IN (coalesce(json_extract(u.implementer, \'$.runtime\'), \'\'), coalesce(json_extract(u.verifier, \'$.runtime\'), \'\')) AND p.hard_used_pct IS NOT NULL AND p.remaining_pct IS NOT NULL AND 100 - p.remaining_pct >= p.hard_used_pct ORDER BY p._key ASC LIMIT 1) AS hard_key, (SELECT p._key FROM object_credit_pool AS p WHERE p.provider <> \'\' AND p.provider IN (coalesce(json_extract(u.implementer, \'$.runtime\'), \'\'), coalesce(json_extract(u.verifier, \'$.runtime\'), \'\')) AND p.soft_used_pct IS NOT NULL AND p.remaining_pct IS NOT NULL AND 100 - p.remaining_pct >= p.soft_used_pct ORDER BY p._key ASC LIMIT 1) AS soft_key FROM object_unit AS u WHERE u.state = \'ready\' AND coalesce(u.repository, \'\') <> \'\') AS a) AS q ORDER BY q.priority ASC, q.ready_at ASC, q.unit ASC'
    b["functions"]["sql_design_forest"]["sql"] = 'SELECT row FROM (SELECT 0 AS s0, 0 AS s1, \'\' AS s2, 0 AS s3, 0 AS s4, \'\' AS s5, \'wave intent lead state mode line live stopped questions overlap wait wait_lead\' AS row UNION ALL SELECT 1, 0, \'\', 0, 0, \'\', \'* \' || CASE WHEN coalesce(:intent, \'\') = \'\' THEN \'*\' ELSE CASE WHEN coalesce(:intent, \'\') = \'\' THEN \'~\' WHEN length(CAST(:intent AS BLOB))<=64 AND length(CAST(:intent AS BLOB))=length(:intent) AND :intent NOT GLOB \'*[^A-Za-z0-9._:-]*\' THEN :intent ELSE \'?\' END END || \' \' || CASE WHEN coalesce(:intent, \'\') = \'\' THEN \'~\' ELSE CASE WHEN coalesce((SELECT i.lead_session FROM object_intent AS i WHERE i._key = :intent ORDER BY i._key ASC LIMIT 1), \'\') = \'\' THEN \'~\' WHEN length(CAST((SELECT i.lead_session FROM object_intent AS i WHERE i._key = :intent ORDER BY i._key ASC LIMIT 1) AS BLOB))<=64 AND length(CAST((SELECT i.lead_session FROM object_intent AS i WHERE i._key = :intent ORDER BY i._key ASC LIMIT 1) AS BLOB))=length((SELECT i.lead_session FROM object_intent AS i WHERE i._key = :intent ORDER BY i._key ASC LIMIT 1)) AND (SELECT i.lead_session FROM object_intent AS i WHERE i._key = :intent ORDER BY i._key ASC LIMIT 1) NOT GLOB \'*[^A-Za-z0-9._:-]*\' THEN (SELECT i.lead_session FROM object_intent AS i WHERE i._key = :intent ORDER BY i._key ASC LIMIT 1) ELSE \'?\' END END || \' - - - 0 0 \' || min((SELECT count(*) FROM object_question AS q WHERE q.state = \'open\' AND q."to" = \'design_lead\' AND q.wave IS NULL AND (coalesce(:intent, \'\') = \'\' OR json_extract(q.intent, \'$.native_key\') = :intent OR EXISTS (SELECT 1 FROM object_unit AS qu WHERE qu._key = json_extract(q.unit, \'$.native_key\') AND json_extract(qu.intent, \'$.native_key\') = :intent))), 999) || \' 0 more:\' || max(0, (SELECT count(*) FROM object_wave AS wc WHERE wc.state IN (\'planned\', \'running\', \'blocked\') AND (coalesce(:intent, \'\') = \'\' OR json_extract(wc.intent, \'$.native_key\') = :intent)) - (CASE WHEN coalesce(:intent, \'\') = \'\' THEN 8 ELSE 10 END)) || \' ~\' UNION ALL SELECT 2, wl.iprio, wl.ik, wl.wprio, wl.wnum, wl.wkey, wl.wave_tok || \' \' || CASE WHEN coalesce(:intent, \'\') = \'\' THEN wl.intent_tok ELSE \'=\' END || \' \' || CASE WHEN coalesce(:intent, \'\') = \'\' THEN wl.lead_tok ELSE \'=\' END || \' \' || wl.state || \' \' || wl.mode || \' \' || wl.line || \' \' || wl.live_n || \' \' || wl.stopped_n || \' \' || wl.q_n || \' \' || wl.overlap_n || \' \' || wl.wait_pair FROM (SELECT * FROM (SELECT w._key AS wkey, CASE WHEN coalesce(w.selector,\'\')<>\'\' AND length(CAST(w.selector AS BLOB))<=80 AND length(CAST(w.selector AS BLOB))=length(w.selector) AND w.selector NOT GLOB \'*[^A-Za-z0-9._:/-]*\' THEN w.selector WHEN length(CAST(w._key AS BLOB))<=80 AND length(CAST(w._key AS BLOB))=length(w._key) AND w._key NOT GLOB \'*[^A-Za-z0-9._:/-]*\' THEN w._key ELSE \'?\' END AS wave_tok, coalesce(json_extract(w.intent, \'$.native_key\'), \'\') AS ik, CASE WHEN coalesce(json_extract(w.intent, \'$.native_key\'), \'\') = \'\' THEN \'~\' WHEN length(CAST(json_extract(w.intent, \'$.native_key\') AS BLOB))<=64 AND length(CAST(json_extract(w.intent, \'$.native_key\') AS BLOB))=length(json_extract(w.intent, \'$.native_key\')) AND json_extract(w.intent, \'$.native_key\') NOT GLOB \'*[^A-Za-z0-9._:-]*\' THEN json_extract(w.intent, \'$.native_key\') ELSE \'?\' END AS intent_tok, coalesce((SELECT i.priority FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1), 99) AS iprio, CASE WHEN coalesce((SELECT i.lead_session FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1), \'\') = \'\' THEN \'~\' WHEN length(CAST((SELECT i.lead_session FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1) AS BLOB))<=64 AND length(CAST((SELECT i.lead_session FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1) AS BLOB))=length((SELECT i.lead_session FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1)) AND (SELECT i.lead_session FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1) NOT GLOB \'*[^A-Za-z0-9._:-]*\' THEN (SELECT i.lead_session FROM object_intent AS i WHERE i._key = json_extract(w.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1) ELSE \'?\' END AS lead_tok, w.state AS state, coalesce(nullif(w.mode, \'\'), \'~\') AS mode, coalesce(nullif(w.line, \'\'), \'platform\') AS line, w.priority AS wprio, w.number AS wnum, min((SELECT count(*) FROM object_unit AS u WHERE u.state IN (\'ready\', \'running\', \'accepted\') AND (json_extract(u.wave_ref, \'$.native_key\') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, \'$.native_key\') = json_extract(w.intent, \'$.native_key\')))), 999) AS live_n, min((SELECT count(*) FROM object_unit AS u WHERE u.state = \'stopped\' AND (json_extract(u.wave_ref, \'$.native_key\') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, \'$.native_key\') = json_extract(w.intent, \'$.native_key\')))), 999) AS stopped_n, min((SELECT count(*) FROM object_question AS q WHERE q.state = \'open\' AND q."to" = \'design_lead\' AND (json_extract(q.wave, \'$.native_key\') = w._key OR (q.wave IS NULL AND json_extract(q.unit, \'$.native_key\') IN (SELECT u2._key FROM object_unit AS u2 WHERE json_extract(u2.wave_ref, \'$.native_key\') = w._key OR (u2.wave_ref IS NULL AND u2.wave = w.number AND json_extract(u2.intent, \'$.native_key\') = json_extract(w.intent, \'$.native_key\')))))), 999) AS q_n, min((SELECT count(DISTINCT x.value) FROM object_unit AS a JOIN json_each(a.write_set) AS x JOIN object_unit AS b ON a._key <> b._key JOIN json_each(b.write_set) AS y WHERE a.state IN (\'ready\', \'running\') AND b.state IN (\'ready\', \'running\') AND coalesce(a.repository, \'\') = coalesce(b.repository, \'\') AND coalesce(json_extract(a.intent, \'$.native_key\'), \'\') <> coalesce(json_extract(b.intent, \'$.native_key\'), \'\') AND (json_extract(a.wave_ref, \'$.native_key\') = w._key OR (a.wave_ref IS NULL AND a.wave = w.number AND json_extract(a.intent, \'$.native_key\') = json_extract(w.intent, \'$.native_key\'))) AND (x.value = y.value OR (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) OR (y.value LIKE \'%/**\' AND substr(x.value, 1, length(y.value) - 2) = substr(y.value, 1, length(y.value) - 2)))), 999) AS overlap_n, coalesce((SELECT CASE WHEN nu."constraint" = \'dependency_not_merged\' THEN \'dep:\' ELSE \'ws:\' END || CASE WHEN length(CAST(nu.blocker AS BLOB))<=80 AND length(CAST(nu.blocker AS BLOB))=length(nu.blocker) AND nu.blocker NOT GLOB \'*[^A-Za-z0-9._:/-]*\' THEN nu.blocker ELSE \'?\' END || \' \' || CASE WHEN coalesce((SELECT bi.lead_session FROM object_intent AS bi WHERE bi._key = json_extract(bu.intent, \'$.native_key\') ORDER BY bi._key ASC LIMIT 1), \'\') = \'\' THEN \'~\' WHEN length(CAST((SELECT bi.lead_session FROM object_intent AS bi WHERE bi._key = json_extract(bu.intent, \'$.native_key\') ORDER BY bi._key ASC LIMIT 1) AS BLOB))<=64 AND length(CAST((SELECT bi.lead_session FROM object_intent AS bi WHERE bi._key = json_extract(bu.intent, \'$.native_key\') ORDER BY bi._key ASC LIMIT 1) AS BLOB))=length((SELECT bi.lead_session FROM object_intent AS bi WHERE bi._key = json_extract(bu.intent, \'$.native_key\') ORDER BY bi._key ASC LIMIT 1)) AND (SELECT bi.lead_session FROM object_intent AS bi WHERE bi._key = json_extract(bu.intent, \'$.native_key\') ORDER BY bi._key ASC LIMIT 1) NOT GLOB \'*[^A-Za-z0-9._:-]*\' THEN (SELECT bi.lead_session FROM object_intent AS bi WHERE bi._key = json_extract(bu.intent, \'$.native_key\') ORDER BY bi._key ASC LIMIT 1) ELSE \'?\' END FROM (SELECT q.unit AS unit, q.intent AS intent, q.wave AS wave, q.repository AS repository, q.priority AS priority, q.ready_at AS ready_at, CASE WHEN q.hold_key IS NOT NULL OR q.dep_key IS NOT NULL OR q.active_key IS NOT NULL OR q.older_key IS NOT NULL OR q.hard_key IS NOT NULL OR q.soft_key IS NOT NULL AND q.priority > 1 THEN \'wait\' ELSE \'start_now\' END AS decision, CASE WHEN q.hold_key IS NOT NULL THEN \'held\' WHEN q.dep_key IS NOT NULL THEN \'dependency_not_merged\' WHEN q.active_key IS NOT NULL THEN \'write_set_overlap\' WHEN q.older_key IS NOT NULL THEN \'write_set_wait\' WHEN q.hard_key IS NOT NULL THEN \'pool_hard\' WHEN q.soft_key IS NOT NULL AND q.priority > 1 THEN \'pool_soft\' ELSE \'\' END AS "constraint", CASE WHEN q.hold_key IS NOT NULL THEN q.hold_key WHEN q.dep_key IS NOT NULL THEN q.dep_key WHEN q.active_key IS NOT NULL THEN q.active_key WHEN q.older_key IS NOT NULL THEN q.older_key WHEN q.hard_key IS NOT NULL THEN q.hard_key WHEN q.soft_key IS NOT NULL AND q.priority > 1 THEN q.soft_key ELSE \'\' END AS blocker, q.queue_pos AS queue_pos FROM (SELECT a.*, (SELECT h._key FROM object_hold AS h WHERE h.status = \'active\' AND (json_extract(h.unit, \'$.native_key\') = a.unit OR (json_extract(h.subject, \'$.object_type\') = \'unit\' AND json_extract(h.subject, \'$.native_key\') = a.unit) OR (a.intent <> \'\' AND (json_extract(h.intent, \'$.native_key\') = a.intent OR (json_extract(h.subject, \'$.object_type\') = \'intent\' AND json_extract(h.subject, \'$.native_key\') = a.intent))) OR (a.wave <> \'\' AND json_extract(h.subject, \'$.object_type\') = \'wave\' AND json_extract(h.subject, \'$.native_key\') = a.wave)) ORDER BY h._key ASC LIMIT 1) AS hold_key, 1 + (SELECT count(*) FROM object_unit AS o WHERE o.state = \'ready\' AND coalesce(o.repository, \'\') <> \'\' AND (coalesce((SELECT w.priority FROM object_wave AS w WHERE (json_extract(o.wave_ref, \'$.native_key\') = w._key OR (o.wave_ref IS NULL AND o.wave = w.number AND json_extract(w.intent, \'$.native_key\') = json_extract(o.intent, \'$.native_key\'))) ORDER BY w._key ASC LIMIT 1), (SELECT i.priority FROM object_intent AS i WHERE i._key = json_extract(o.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1), 99), coalesce(o.ready_at, \'\'), o._key) < (a.priority, a.ready_at, a.unit)) AS queue_pos FROM (SELECT u._key AS unit, coalesce(json_extract(u.intent, \'$.native_key\'), \'\') AS intent, coalesce((SELECT w._key FROM object_wave AS w WHERE (json_extract(u.wave_ref, \'$.native_key\') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(w.intent, \'$.native_key\') = json_extract(u.intent, \'$.native_key\'))) ORDER BY w._key ASC LIMIT 1), \'\') AS wave, u.repository AS repository, coalesce((SELECT w.priority FROM object_wave AS w WHERE (json_extract(u.wave_ref, \'$.native_key\') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(w.intent, \'$.native_key\') = json_extract(u.intent, \'$.native_key\'))) ORDER BY w._key ASC LIMIT 1), (SELECT i.priority FROM object_intent AS i WHERE i._key = json_extract(u.intent, \'$.native_key\') ORDER BY i._key ASC LIMIT 1), 99) AS priority, coalesce(u.ready_at, \'\') AS ready_at, (SELECT json_extract(d.value, \'$.native_key\') FROM json_each(u.depends_on) AS d WHERE NOT EXISTS (SELECT 1 FROM object_unit AS du WHERE du._key = json_extract(d.value, \'$.native_key\') AND du.state IN (\'merged\', \'done\')) ORDER BY d.key ASC LIMIT 1) AS dep_key, (SELECT b._key FROM object_unit AS b JOIN json_each(b.write_set) AS y JOIN json_each(u.write_set) AS x WHERE b._key <> u._key AND b.state IN (\'running\', \'accepted\', \'stopped\') AND coalesce(b.repository, \'\') = u.repository AND (x.value = y.value OR (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) OR (y.value LIKE \'%/**\' AND substr(x.value, 1, length(y.value) - 2) = substr(y.value, 1, length(y.value) - 2))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.shared_doc_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.generated_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) ORDER BY b._key ASC LIMIT 1) AS active_key, (SELECT b._key FROM object_unit AS b JOIN json_each(b.write_set) AS y JOIN json_each(u.write_set) AS x WHERE b._key <> u._key AND b.state = \'ready\' AND coalesce(b.repository, \'\') = u.repository AND (x.value = y.value OR (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) OR (y.value LIKE \'%/**\' AND substr(x.value, 1, length(y.value) - 2) = substr(y.value, 1, length(y.value) - 2))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.shared_doc_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) AND NOT EXISTS (SELECT 1 FROM object_repository AS r JOIN json_each(r.generated_paths) AS l WHERE (r._key = u.repository OR r.name = u.repository) AND (l.value = (CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END) OR (l.value LIKE \'%/**\' AND substr((CASE WHEN (x.value LIKE \'%/**\' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) THEN y.value ELSE x.value END), 1, length(l.value) - 2) = substr(l.value, 1, length(l.value) - 2)))) AND (coalesce(b.ready_at, \'\'), b._key) < (coalesce(u.ready_at, \'\'), u._key) ORDER BY coalesce(b.ready_at, \'\') ASC, b._key ASC LIMIT 1) AS older_key, (SELECT p._key FROM object_credit_pool AS p WHERE p.provider <> \'\' AND p.provider IN (coalesce(json_extract(u.implementer, \'$.runtime\'), \'\'), coalesce(json_extract(u.verifier, \'$.runtime\'), \'\')) AND p.hard_used_pct IS NOT NULL AND p.remaining_pct IS NOT NULL AND 100 - p.remaining_pct >= p.hard_used_pct ORDER BY p._key ASC LIMIT 1) AS hard_key, (SELECT p._key FROM object_credit_pool AS p WHERE p.provider <> \'\' AND p.provider IN (coalesce(json_extract(u.implementer, \'$.runtime\'), \'\'), coalesce(json_extract(u.verifier, \'$.runtime\'), \'\')) AND p.soft_used_pct IS NOT NULL AND p.remaining_pct IS NOT NULL AND 100 - p.remaining_pct >= p.soft_used_pct ORDER BY p._key ASC LIMIT 1) AS soft_key FROM object_unit AS u WHERE u.state = \'ready\' AND coalesce(u.repository, \'\') <> \'\') AS a) AS q ORDER BY q.priority ASC, q.ready_at ASC, q.unit ASC) AS nu JOIN object_unit AS bu ON bu._key = nu.blocker WHERE nu.wave = w._key AND nu."constraint" IN (\'dependency_not_merged\', \'write_set_overlap\', \'write_set_wait\') AND coalesce(json_extract(bu.intent, \'$.native_key\'), \'\') <> coalesce(json_extract(w.intent, \'$.native_key\'), \'\') ORDER BY nu.queue_pos ASC, nu.unit ASC LIMIT 1), \'~ ~\') AS wait_pair FROM object_wave AS w WHERE w.state IN (\'planned\', \'running\', \'blocked\') AND (coalesce(:intent, \'\') = \'\' OR json_extract(w.intent, \'$.native_key\') = :intent)) ORDER BY iprio ASC, ik ASC, wprio ASC, wnum ASC, wkey ASC LIMIT CASE WHEN coalesce(:intent, \'\') = \'\' THEN 8 ELSE 10 END) AS wl) ORDER BY s0 ASC, s1 ASC, s2 ASC, s3 ASC, s4 ASC, s5 ASC'
    b["functions"]["sql_next_units"]["sql"] = nu_old
    for g in b["grants"]:
        g["read"] = [x for x in g["read"] if x not in ("offload_archive", "suppression")]
        g["actions"] = [x for x in g["actions"] if x not in ("close_offload_archive", "end_suppression", "import_offload_archive", "prune_offload_archive", "record_offload_archive", "set_suppression")]
        g["functions"] = [x for x in g["functions"] if x not in ("sql_active_suppressions", "sql_archives_pending_prune", "sql_pace", "sql_pool_daily_share")]
    return b


def before_57(s):
    b = json.loads(json.dumps(s))
    b["version"] = 56
    b["functions"]["sql_work_brief"]["sql"] = "SELECT i._key AS intent_key, i.status AS status, substr(coalesce(i.outcome, ''), 1, 160) AS outcome, (SELECT count(*) FROM object_unit AS u WHERE json_extract(u.intent, '$.native_key') = i._key AND u.state = 'merged') AS units_merged, (SELECT count(*) FROM object_unit AS u WHERE json_extract(u.intent, '$.native_key') = i._key AND u.state = 'draft') AS units_draft, (SELECT count(*) FROM object_unit AS u WHERE json_extract(u.intent, '$.native_key') = i._key AND u.state = 'merged' AND u.use IS NOT NULL AND u.use != '' AND u.use NOT LIKE 'none:%' AND u.used_at IS NULL) AS units_owing_use, (SELECT count(*) FROM object_hold AS h WHERE h.status = 'active') AS active_holds, (SELECT count(*) FROM object_finding AS f WHERE f.state = 'open') AS open_findings, coalesce((SELECT p._key FROM object_credit_pool AS p ORDER BY CASE WHEN p.pool_kind = 'rolling_5h' AND coalesce(p.remaining_pct, 100) >= 15 THEN 1 WHEN p.pool_kind = 'monthly_credit' AND coalesce(p.remaining_pct, 100) > 0 THEN 2 WHEN coalesce(p.remaining_pct, 100) >= 15 THEN 3 ELSE 4 END ASC, CASE WHEN p.pool_kind = 'monthly_credit' THEN coalesce(p.expires_at, '9999-12-31T23:59:59Z') ELSE '9999-12-31T23:59:59Z' END ASC, p.priority ASC, coalesce(p.remaining_pct, 100) DESC, p._key ASC LIMIT 1), '') AS top_credit_pool FROM object_intent AS i WHERE i.status IN ('draft', 'confirmed') ORDER BY i.amended_at ASC, i._key ASC"
    b["functions"]["sql_write_set_overlap"]["sql"] = "SELECT a._key AS unit, b._key AS other_unit, coalesce(json_extract(a.intent, '$.native_key'), '') AS intent, coalesce(json_extract(b.intent, '$.native_key'), '') AS other_intent, a.state AS state, b.state AS other_state, x.value AS pattern FROM object_unit AS a JOIN json_each(a.write_set) AS x JOIN object_unit AS b ON a._key < b._key JOIN json_each(b.write_set) AS y WHERE a.state IN ('draft', 'ready', 'running', 'accepted', 'stopped') AND b.state IN ('draft', 'ready', 'running', 'accepted', 'stopped') AND coalesce(a.repository, '') = coalesce(b.repository, '') AND coalesce(json_extract(a.intent, '$.native_key'), '') <> coalesce(json_extract(b.intent, '$.native_key'), '') AND (x.value = y.value OR (x.value LIKE '%/**' AND substr(y.value, 1, length(x.value) - 2) = substr(x.value, 1, length(x.value) - 2)) OR (y.value LIKE '%/**' AND substr(x.value, 1, length(y.value) - 2) = substr(y.value, 1, length(y.value) - 2))) ORDER BY 1, 2, 7 LIMIT 50"
    b["functions"]["sql_wave_exceptions"]["sql"] = "SELECT 'stopped' AS kind, u._key AS subject, coalesce(u.stop_cause, '') AS detail FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'stopped' UNION ALL SELECT 'ready_waiting', u._key, u.waits_on FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'ready' AND u.ready_at < ont_day(CAST((:now - 1800) AS INTEGER)) || 'T' || substr(printf('%d', 100 + (CAST((:now - 1800) AS INTEGER) % 86400) / 3600), 2) || ':' || substr(printf('%d', 100 + (CAST((:now - 1800) AS INTEGER) % 3600) / 60), 2) || ':' || substr(printf('%d', 100 + CAST((:now - 1800) AS INTEGER) % 60), 2) || 'Z' AND (u.waits_on IN ('start failed', 'no repository') OR substr(u.waits_on, 1, 13) IN ('run refused: ', 'tier over bar') OR substr(u.waits_on, 1, 20) = 'dependency dropped: ') UNION ALL SELECT 'merge_refused', u._key, m.outcome || ' ' || m._key FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' JOIN object_merge AS m ON json_extract(m.unit, '$.native_key') = u._key WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'accepted' AND m.head = u.head AND m.status = 'closed' AND m.outcome IN ('conflict', 'check_failed', 'head_moved', 'review_missing', 'base_moved', 'needs_approval', 'held', 'failed') AND NOT EXISTS (SELECT 1 FROM object_merge AS m2 WHERE json_extract(m2.unit, '$.native_key') = u._key AND m2.head = u.head AND m2._key != m._key AND (m2.status != 'closed' OR m2.queued_at > m.queued_at OR (m2.queued_at = m.queued_at AND m2._key > m._key))) UNION ALL SELECT 'approve', u._key, u.approval_packet_digest FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'accepted' AND coalesce(u.guarded, 0) = 1 AND coalesce(u.approved_head, '') != coalesce(u.head, '') AND u.approval_packet_digest IS NOT NULL UNION ALL SELECT 'packet_missing', u._key, coalesce(u.head, '') FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'accepted' AND coalesce(u.guarded, 0) = 1 AND coalesce(u.approved_head, '') != coalesce(u.head, '') AND u.approval_packet_digest IS NULL UNION ALL SELECT 'amended_after_stop', u._key, u.stop_cause FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'draft' AND u.stop_cause IS NOT NULL UNION ALL SELECT 'effect_unguarded', u._key, coalesce(u.head, '') FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND u.state = 'accepted' AND u.class = 'effect' AND coalesce(u.guarded, 0) != 1 UNION ALL SELECT 'install_failed', u._key, i.outcome || ' ' || i._key FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' JOIN object_merge AS m ON json_extract(m.unit, '$.native_key') = u._key JOIN object_install AS i ON i._key = json_extract(m.install, '$.native_key') WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND m.installed_at IS NOT NULL AND i.outcome IN ('failed', 'failed_restored') UNION ALL SELECT 'finding_open', f._key, u._key FROM object_unit AS u JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' JOIN object_finding AS f ON (json_extract(f.unit, '$.native_key') = u._key OR (json_extract(f.subject, '$.object_type') = 'unit' AND json_extract(f.subject, '$.native_key') = u._key)) WHERE (json_extract(u.wave_ref, '$.native_key') = w._key OR (u.wave_ref IS NULL AND u.wave = w.number AND json_extract(u.intent, '$.native_key') = json_extract(w.intent, '$.native_key'))) AND f.state = 'open' AND (u.state = 'done' OR EXISTS (SELECT 1 FROM object_merge AS m WHERE json_extract(m.unit, '$.native_key') = u._key AND m.installed_at IS NOT NULL)) UNION ALL SELECT 'question_due', q._key, q.due_at FROM object_question AS q JOIN object_wave AS w ON w._key = :wave AND w.state != 'blocked' WHERE json_extract(q.wave, '$.native_key') = w._key AND q.state = 'open' AND q.due_at < ont_day(CAST(:now AS INTEGER)) || 'T' || substr(printf('%d', 100 + (CAST(:now AS INTEGER) % 86400) / 3600), 2) || ':' || substr(printf('%d', 100 + (CAST(:now AS INTEGER) % 3600) / 60), 2) || ':' || substr(printf('%d', 100 + CAST(:now AS INTEGER) % 60), 2) || 'Z' ORDER BY 1 ASC, 2 ASC, 3 ASC LIMIT 1000"
    for fn_name in ("sql_ontology_governance_metrics", "sql_decisions_due"):
        b["functions"].pop(fn_name, None)
    b["action_types"]["ready_unit"]["submission_criteria"] = [
        c for c in b["action_types"]["ready_unit"]["submission_criteria"]
        if c["code"] != "objective_use_required"
    ]
    for g in b["grants"]:
        if "role" not in g or g["role"] in ("lead", "rule"):
            g["functions"] = [n for n in g["functions"] if n not in ("sql_ontology_governance_metrics", "sql_decisions_due")]
    return b


def before_59(s):
    out = json.loads(json.dumps(s))
    out["version"] = 58
    vt = out["value_types"]
    vt["act_class"]["enum"] = [v for v in vt["act_class"]["enum"] if v not in ("standing_policy_grant", "standing_policy_enforce")]
    vt["archive_class_kind"]["enum"] = [v for v in vt["archive_class_kind"]["enum"] if v not in ("codex-homes", "deliver-reviews-gt7d")]
    for k in ("keyid_16_hex", "prune_verification_profile", "standing_policy_status", "standing_policy_mode", "attestation_kind"):
        vt.pop(k, None)
    oa_props = out["object_types"]["offload_archive"]["properties"]
    for k in ("ciphertext_sha256", "recipient_keyid", "pipeline_digest", "verified_at", "prune_policy_id", "attestation_id", "legacy_v2_only"):
        oa_props.pop(k, None)
    out["object_types"].pop("standing_prune_policy", None)
    out["object_types"].pop("restore_attestation", None)
    for k in (
        "sql_policy_scope_valid", "sql_policy_expiry_valid", "sql_policy_word_target",
        "sql_policy_burnin_ready", "sql_auto_prune_gate_ok", "sql_attestation_fresh_for_class",
        "sql_legacy_flag_ok",
    ):
        out["functions"].pop(k, None)
    for k in (
        "grant_standing_prune_policy", "promote_standing_prune_policy", "revoke_standing_prune_policy",
        "record_restore_attestation", "record_key_canary", "stamp_offload_verified_at",
        "auto_prune_offload_archive",
    ):
        out["action_types"].pop(k, None)
    for crit in out["action_types"]["grant_owner_word"]["submission_criteria"]:
        if crit.get("code") == "act_unnamed":
            for branch in crit.get("any", []):
                for cond in branch.get("all", []):
                    if "in" in cond and cond["in"][0] == "$act_class":
                        cond["in"][1] = [v for v in cond["in"][1] if v not in ("standing_policy_grant", "standing_policy_enforce")]
    roa = out["action_types"]["record_offload_archive"]
    for k in ("ciphertext_sha256", "recipient_keyid", "pipeline_digest"):
        roa["parameters"].pop(k, None)
        roa["rules"][0]["set"].pop(k, None)
    coa = out["action_types"]["close_offload_archive"]
    coa["description"] = "Transition a pruned offload_archive to closed using the same consumed deletion owner_word bound to the archive."
    coa["parameters"]["owner_word"]["required"] = True
    coa["parameters"].pop("prune_policy_id", None)
    coa["submission_criteria"] = [
        {"code": "archive_close_actor_denied", "message": "only lead may close an offload_archive", "all": [{"actor": {"role": "lead"}}]},
        {"code": "archive_close_precondition", "message": "only a pruned offload_archive may transition to closed (R32)", "all": [{"exists": "$archive"}, {"eq": ["$archive.state", "pruned"]}]},
        {"code": "archive_close_owner_word", "message": "closing requires the same used deletion owner_word bound to the pruned archive and word_target", "all": [
            {"exists": "$owner_word"}, {"eq": ["$owner_word.status", "used"]}, {"eq": ["$owner_word.act_class", "deletion"]},
            {"present": "$owner_word.target"}, {"present": "$archive.word_target"}, {"eq": ["$owner_word.target", "$archive.word_target"]},
            {"present": "$archive.owner_word"}, {"eq": ["$archive.owner_word", "$owner_word"]},
        ]},
    ]
    out["grants"] = [g for g in out["grants"] if g.get("role") not in ("prune_runner", "attest_verifier")]
    base_read = sorted(x for x in out["grants"][0]["read"] if x not in ("restore_attestation", "standing_prune_policy"))
    all_actions = sorted(out["action_types"].keys())
    all_fns = sorted(out["functions"].keys())
    out["grants"][0]["read"] = base_read
    out["grants"][0]["functions"] = all_fns
    for g in out["grants"][1:]:
        if g.get("role") == "lead":
            g["read"] = list(base_read)
            g["actions"] = list(all_actions)
            g["functions"] = list(all_fns)
        elif g.get("role") == "rule":
            g["read"] = list(base_read)
            g["functions"] = list(all_fns)
        elif g.get("actions"):
            g["read"] = list(base_read)
    return out


def before_58(s):
    out = json.loads(json.dumps(s))
    out["version"] = 57
    out["value_types"]["archive_class_kind"]["enum"] = [
        v for v in out["value_types"]["archive_class_kind"]["enum"]
        if v not in ("ont-v2-frozen", "pg-hot-dumps-old")
    ]
    return out


schema_58 = before_59(schema)
schema_57 = before_58(schema_58)
schema_56 = before_57(schema_57)
schema_56_text = json.dumps(schema_56, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_56_text.encode()).hexdigest() == "49ff87703e10af03629a971b2c5d956a978ef48ab3a8801c6bb03c8736144a62", hashlib.sha256(schema_56_text.encode()).hexdigest()
schema_55 = before_56(schema_56)
schema_55_text = json.dumps(schema_55, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_55_text.encode()).hexdigest() == "f76a1cf9e526c05c575ef2b8edfb324a374c6f34cdc47606028c1d50acff9d8c", hashlib.sha256(schema_55_text.encode()).hexdigest()
schema_54 = before_55(schema_55)
schema_54_text = json.dumps(schema_54, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_54_text.encode()).hexdigest() == "e9a3afec9febe1aa7c6025a379adb2b783059dba34561d87942a4d6689c2848e"
schema_53 = before_54(schema_54)
schema_53_text = json.dumps(schema_53, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_53_text.encode()).hexdigest() == "14917743e6dc7f6da9d7926da557b8a88a6dddc2b6b0095634b6b9a995288253"
schema_52 = before_53(schema_53)
schema_52_text = json.dumps(schema_52, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_52_text.encode()).hexdigest() == "6e674af9266badaad6d0288c7b2c2461c06907f7b055a77e6741b21bc4813287"
schema_51 = before_52(schema_52)
schema_51_text = json.dumps(schema_51, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_51_text.encode()).hexdigest() == "3d9914b4070493185ddfab87f2352c1a0e49fc4d3bb53da6d3e0cf423ba9a09f"
schema_50 = before_51(schema_51)
schema_49 = before_50(schema_50)
SCHEMA_49 = STORE.parent / "work49.schema.json"
schema_49_text = json.dumps(schema_49, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_49_text.encode()).hexdigest() == "470712d2adfc07886e955e33a53dbe7ebeefbad797ec77e10509272759d54b22"
SCHEMA_49.write_text(schema_49_text, encoding="utf-8")

# The schema of version 48: the schema of version 49 less the model family of version 49 (section 25), held to the bytes
# ontology/README.md pins for version 48. Section 24 installs it.
def before_49(s):
    b = json.loads(json.dumps(s))
    b["version"] = 48
    b["value_types"]["model_family"]["enum"].remove("dependabot")
    return b


schema_48 = before_49(schema_49)
SCHEMA_48 = STORE.parent / "work48.schema.json"
schema_48_text = json.dumps(schema_48, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_48_text.encode()).hexdigest() == "aa51019bfaedb01b233db85f5ead3729337f91795f3130a1b6ea0c04d5d81b01"
SCHEMA_48.write_text(schema_48_text, encoding="utf-8")

# The schema of version 47: the schema of version 48 less the grant of version 48 (section 24), held to the bytes
# ontology/README.md pins for version 47. Section 23 installs it.
def before_48(s):
    b = json.loads(json.dumps(s))
    b["version"] = 47
    for g in b["grants"]:
        if g.get("role") == "dispatch":
            g["actions"] = [n for n in g["actions"] if n != "ready_unit"]
    return b


schema_47 = before_48(schema_48)
SCHEMA_47 = STORE.parent / "work47.schema.json"
schema_47_text = json.dumps(schema_47, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_47_text.encode()).hexdigest() == "6553f2634d156d598dfe078edc20bacf88e490359dda2f69e3ceca92da273f7b"
SCHEMA_47.write_text(schema_47_text, encoding="utf-8")

# The schema of version 46: the schema of version 47 less the additions of version 47 (section 23), held to the bytes
# ontology/README.md pins for version 46. Section 22 installs it.
ADDED_47 = (("actions", "record_approval_packet"), ("functions", "sql_wave_exceptions"))


def before_47(s):
    b = json.loads(json.dumps(s))
    b["version"] = 46
    for p in ("approval_packet_at", "approval_packet_digest"):
        del b["object_types"]["unit"]["properties"][p]
    del b["action_types"]["record_approval_packet"]
    del b["functions"]["sql_wave_exceptions"]
    del b["views"]["waves_of_intent"]
    for g in b["grants"]:
        for k, name in ADDED_47:
            if name in g.get(k, []):
                g[k] = [n for n in g[k] if n != name]
    return b


schema_46 = before_47(schema_47)
SCHEMA_46 = STORE.parent / "work46.schema.json"
schema_46_text = json.dumps(schema_46, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_46_text.encode()).hexdigest() == "b46affda6036e73384d20b0fd39b6d1c5094f16dd3fc195fa856d684b93549c3"
SCHEMA_46.write_text(schema_46_text, encoding="utf-8")

# The schema of version 45: the schema of version 46 with the members version 46 removed put back where they were and
# their names back in the grants, held to the bytes ontology/README.md pins for version 45. Sections 20 to 22 read the
# schemas of versions 43 to 45 from it.
REMOVED_46 = [  # (member, the member it follows, name, its JSON on version 45), in the order of version 45
    ('value_types', 'session_risk_tier', 'session_event_kind', json.loads(r'''{"base":"string","enum":["step_run","signal_wait","signal_recv","checkpoint","error"]}''')),
    ('value_types', 'session_event_kind', 'disposition_verdict', json.loads(r'''{"base":"string","enum":["allow","defer","block","escalate","dismiss"]}''')),
    ('value_types', 'disposition_verdict', 'spoke_mode', json.loads(r'''{"base":"string","enum":["connected","intermittent","detached"]}''')),
    ('value_types', 'spoke_mode', 'release_action', json.loads(r'''{"base":"string","enum":["install","upgrade","rollback","no_op"]}''')),
    ('value_types', 'release_action', 'release_plan_status', json.loads(r'''{"base":"string","enum":["planned","blocked","deferred"]}''')),
    ('object_types', 'agent_session', 'session_event', json.loads(r'''{"description":"One append-only durable execution ledger entry for an agent_session (step_run, signal_wait, signal_recv, checkpoint, error).","owner":"ontology","primary_key":{"from":"$action_id"},"title":"step_name","properties":{"session":{"type":{"ref":"agent_session"},"required":true,"description":"Session owning this ledger event."},"seq":{"type":"integer","required":true,"description":"Monotonic ledger sequence number."},"kind":{"type":{"value_type":"session_event_kind"},"required":true,"description":"Durable event kind."},"idempotency_key":{"type":"string","required":true,"max_bytes":200,"description":"Key guaranteeing exactly-once replay deduplication."},"step_name":{"type":"string","required":true,"max_bytes":128,"description":"Logical step or signal name."},"outcome":{"type":"string","required":true,"max_bytes":128,"description":"Short outcome code."},"payload_digest":{"type":{"value_type":"sha256_hex"},"required":true,"description":"SHA-256 digest of canonical event payload JSON."},"at":{"type":{"value_type":"utc_time"},"required":true,"description":"UTC timestamp when recorded."}}}''')),
    ('object_types', 'automation_rule', 'disposition', json.loads(r'''{"description":"Recorded triage or gate disposition on a subject (intent, unit, finding, host or agent_session).","owner":"ontology","primary_key":{"from":"$action_id"},"title":"verdict","properties":{"subject":{"type":{"ref":"subject"},"required":true,"description":"Subject the disposition applies to."},"verdict":{"type":{"value_type":"disposition_verdict"},"required":true,"description":"Disposition decision."},"reason":{"type":"string","required":true,"max_bytes":600,"description":"Concise rationale for the disposition."},"by":{"type":"string","required":true,"max_bytes":120,"description":"Actor or service recording the disposition."},"at":{"type":{"value_type":"utc_time"},"required":true,"description":"UTC timestamp when recorded."}}}''')),
    ('object_types', 'check_run', 'release_plan', json.loads(r'''{"description":"Apollo-grade release plan evaluation record with spoke mode, blocking constraints and recall outcome.","owner":"ontology","primary_key":{"from":"$action_id"},"title":"product","properties":{"product":{"type":"string","required":true,"max_bytes":128,"description":"Target product name (e.g. lifecycle-platform, academy-platform, lifecycle-corpus)."},"channel":{"type":"string","required":true,"max_bytes":64,"description":"Apollo release channel (release, canary, dev)."},"spoke":{"type":"string","required":true,"max_bytes":128,"description":"Target deployment spoke (e.g. vps, pc)."},"spoke_mode":{"type":{"value_type":"spoke_mode"},"required":true,"description":"Connectivity posture of the target spoke."},"from_commit":{"type":{"value_type":"commit_or_digest"},"required":false,"description":"Previously installed commit, if any."},"to_commit":{"type":{"value_type":"commit_or_digest"},"required":true,"description":"Target commit to install, upgrade or roll back to."},"action":{"type":{"value_type":"release_action"},"required":true,"description":"Computed plan action."},"status":{"type":{"value_type":"release_plan_status"},"required":true,"description":"Plan resolution status (planned, blocked, deferred)."},"blocking_constraints":{"type":{"array":"string"},"required":false,"description":"Constraint codes blocking execution, when blocked."},"recalled":{"type":"boolean","required":true,"description":"True when post-install health gate triggered AutoRecall."},"at":{"type":{"value_type":"utc_time"},"required":true,"description":"UTC timestamp when evaluated."}}}''')),
    ('link_types', 'agent_session_intent', 'session_event_session', json.loads(r'''{"from":"session_event","via":"session","to":"agent_session","cardinality":"many_to_one","names":{"forward":"session_event_session","reverse":"agent_session_events"}}''')),
    ('link_types', 'session_event_session', 'disposition_subject', json.loads(r'''{"from":"disposition","via":"subject","to":"subject","cardinality":"many_to_one","names":{"forward":"disposition_subject","reverse":"subject_dispositions"}}''')),
    ('action_types', 'transition_agent_session', 'record_session_event', json.loads(r'''{"description":"Append one durable ledger event for an existing agent_session.","parameters":{"session":{"type":{"ref":"agent_session"},"required":true},"seq":{"type":"integer","required":true},"kind":{"type":{"value_type":"session_event_kind"},"required":true},"idempotency_key":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":200},"step_name":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":128},"outcome":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":128},"payload_digest":{"type":{"value_type":"sha256_hex"},"required":true}},"submission_criteria":[{"code":"session_not_found","message":"Choose an existing agent_session.","all":[{"exists":"$session"}]}],"rules":[{"create_object":"session_event","set":{"session":"$session","seq":"$seq","kind":"$kind","idempotency_key":"$idempotency_key","step_name":"$step_name","outcome":"$outcome","payload_digest":"$payload_digest","at":"$now"}}]}''')),
    ('action_types', 'upsert_automation_rule', 'record_disposition', json.loads(r'''{"description":"Record a triage or gate disposition against a subject.","parameters":{"subject":{"type":{"ref":"subject"},"required":true},"verdict":{"type":{"value_type":"disposition_verdict"},"required":true},"reason":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":600},"by":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":120}},"submission_criteria":[{"code":"subject_not_found","message":"Choose an existing subject.","all":[{"exists":"$subject"}]}],"rules":[{"create_object":"disposition","set":{"subject":"$subject","verdict":"$verdict","reason":"$reason","by":"$by","at":"$now"}}]}''')),
    ('action_types', 'record_check_run', 'record_release_plan', json.loads(r'''{"description":"Record one Apollo CD release plan evaluation and optional recall outcome.","parameters":{"product":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":128},"channel":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":64},"spoke":{"type":{"value_type":"nonempty_text"},"required":true,"max_bytes":128},"spoke_mode":{"type":{"value_type":"spoke_mode"},"required":true},"from_commit":{"type":{"value_type":"commit_or_digest"},"required":false},"to_commit":{"type":{"value_type":"commit_or_digest"},"required":true},"action":{"type":{"value_type":"release_action"},"required":true},"status":{"type":{"value_type":"release_plan_status"},"required":true},"blocking_constraints":{"type":{"array":"string"},"required":false},"recalled":{"type":"boolean","required":true}},"submission_criteria":[],"rules":[{"create_object":"release_plan","set":{"product":"$product","channel":"$channel","spoke":"$spoke","spoke_mode":"$spoke_mode","from_commit":"$from_commit","to_commit":"$to_commit","action":"$action","status":"$status","blocking_constraints":"$blocking_constraints","recalled":"$recalled","at":"$now"}}]}''')),
    ('functions', 'sql_open_sessions', 'sql_release_plans', json.loads(r'''{"kind":"sql","description":"List recent object_release_plan rows ordered by at descending.","parameters":{"product":{"type":"string","required":false,"description":"Optional product name filter."},"limit":{"type":"integer","required":false,"description":"Maximum rows to return (default 50)."}},"returns":{"array":{"struct":{"key":"string","product":"string","channel":"string","spoke":"string","spoke_mode":"string","action":"string","status":"string","to_commit":"string","recalled":"boolean","at":"string"}}},"sql":"SELECT p._key AS key, p.product AS product, p.channel AS channel, p.spoke AS spoke, p.spoke_mode AS spoke_mode, p.action AS action, p.status AS status, p.to_commit AS to_commit, iif(p.recalled = 1, 1, 0) AS recalled, p.at AS at FROM object_release_plan AS p WHERE (:product IS NULL OR p.product = :product) ORDER BY p.at DESC, p._key DESC LIMIT coalesce(:limit, 50)","answer_bytes":65536}''')),
]
GRANTS_46 = [{"read": ["disposition", "release_plan", "session_event"], "derive": ["disposition", "release_plan", "session_event"], "functions": ["sql_release_plans"]}, {"read": ["disposition", "release_plan", "session_event"], "actions": ["record_disposition", "record_release_plan", "record_session_event"], "functions": ["sql_release_plans"]}, {"read": ["disposition", "release_plan", "session_event"], "actions": ["record_session_event"]}, {"read": ["disposition", "release_plan", "session_event"], "actions": ["record_release_plan"], "functions": ["sql_release_plans"]}, {"read": ["disposition", "release_plan", "session_event"], "actions": ["record_disposition"]}, {"read": ["disposition", "release_plan", "session_event"]}, {"read": ["disposition", "release_plan", "session_event"]}, {}, {}, {}, {}, {}]  # per grant, in order: what it held of the removed members


def put_after(members, after, name, value):
    items = list(members.items())
    at = [k for k, _ in items].index(after) + 1 if after else 0
    items.insert(at, (name, value))
    members.clear()
    members.update(items)


def before_46(s):
    b = json.loads(json.dumps(s))
    b["version"] = 45
    for member, after, name, value in REMOVED_46:
        put_after(b[member], after, name, value)
    for g, held in zip(b["grants"], GRANTS_46):
        for k, names in held.items():
            g[k] = sorted(g[k] + names)
    return b


schema_45 = before_46(schema_46)
SCHEMA_45 = STORE.parent / "work45.schema.json"
schema_45_text = json.dumps(schema_45, indent=1, ensure_ascii=False) + "\n"
assert hashlib.sha256(schema_45_text.encode()).hexdigest() == "0fb31cc8770097328d84b4c993a989103fb2fd883fd822ab5929c0deb6b1c8b3"
SCHEMA_45.write_text(schema_45_text, encoding="utf-8")

# The schema of version 44: this file less the additions of version 45 (section 21), held there to the bytes
# ontology/README.md pins for version 44. Section 20 reads the schema before version 44 from it.
CARRIES = ("carry_hold_role", "carry_install_role")


def before_45(s):
    b = json.loads(json.dumps(s))
    b["version"] = 44
    del b["value_types"]["role_source"]
    del b["value_types"]["word_class"]
    for t in ("install", "hold"):
        for p in ("role", "role_from"):
            del b["object_types"][t]["properties"][p]
    for a in ("start_install", "lift_hold"):
        for p in ("role", "role_from"):
            del b["action_types"][a]["rules"][0]["set"][p]
    for a in CARRIES:
        del b["action_types"][a]
    for g in b["grants"]:
        g["actions"] = [a for a in g["actions"] if a not in CARRIES]
    f = b["functions"]["sql_owner_words"]
    del f["parameters"]["class"]
    f["sql"] = f["sql"].split("\nUNION ALL SELECT 'installs_by_class'")[0] + "\nORDER BY measure ASC, key ASC"
    f["description"] = f["description"].split("; installs and hold lifts by class")[0] + "."
    return b


# 20. work@44: nine properties carry restricted (engine specs/ont/schema-language.md R36). The plan from the version
# before, this schema without the nine marks, is nine restricted_added changes, none breaking and none uncovered; a
# search or get with export: true answers none of the nine (engine specs/ont/read-sql.md R44) while one without it
# answers them as before; a where on one of them under export and a log with export are refused.
RESTRICTED = {"request": ["reading", "words"], "hold": ["effect", "lift_reason"], "question": ["answer", "text"],
              "unit": ["notes", "stop_detail"], "intent": ["notes"]}
marked = {t: sorted(p for p, d in o["properties"].items() if d.get("restricted") is True)
          for t, o in schema["object_types"].items()}
assert {t: ps for t, ps in marked.items() if ps} == RESTRICTED, marked
# The plan of version 44 itself: this schema less the additions of version 45, over its version before.
schema_44 = before_45(schema_45)
schema_44_file = STORE.parent / "work-44.schema.json"
schema_44_file.write_text(json.dumps(schema_44, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
prior = json.loads(json.dumps(schema_44))
prior["version"] -= 1
for t, ps in RESTRICTED.items():
    for p in ps:
        del prior["object_types"][t]["properties"][p]["restricted"]
prior_file = STORE.parent / "work-prior.schema.json"
prior_file.write_text(json.dumps(prior, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
STORE_PRIOR = STORE.parent / "store-prior"
STORE_PRIOR.mkdir(mode=0o700)
(STORE_PRIOR / "roles.json").write_text((STORE / "roles.json").read_text(encoding="utf-8"), encoding="utf-8")


def ont_prior(args):
    p = subprocess.run([ONT, "--store", str(STORE_PRIOR)] + args, input="", text=True, capture_output=True, env=BASE_ENV, timeout=60)
    out = json.loads(p.stdout)
    assert p.returncode == 0 and out.get("status") == "ok", f"ont {args}: rc={p.returncode} out={out} err={p.stderr!r}"
    return out


ont_prior(["schema", "install", str(prior_file)])
plan_r = ont_prior(["schema", "plan", str(schema_44_file)])
want = sorted("/object_types/%s/properties/%s" % (t, p) for t, ps in RESTRICTED.items() for p in ps)
assert sorted(c["pointer"] for c in plan_r["changes"]) == want, plan_r
assert all(c["kind"] == "restricted_added" and c["breaking"] is False and c["heads"] == 0 and c["migration"] is None
           for c in plan_r["changes"]), plan_r
assert plan_r["breaking"] is False and plan_r["uncovered"] == [], plan_r
print("work@%d -> work@%d plan: %d restricted_added, breaking: no, uncovered: 0, plan_sha256: %s"
      % (prior["version"], schema_44["version"], len(plan_r["changes"]), plan_r["plan_sha256"]))

# A value in each of the nine: a unit with notes stopped with a detail, an intent's notes; the request words and
# reading, the lifted hold's effect and lift reason and the answered question's text and answer are written above.
notes_u = next_unit("r-notes", ["restricted/**"], intent=intent_m, notes="Restricted notes of the unit.")
apply("start_unit", "r-notes-start", {"unit": notes_u, "intent": intent_m}, role="dispatch")
apply("stop_unit", "r-notes-stop", {"unit": notes_u, "cause": "failed_check", "detail": "Restricted detail of the stop."})
apply("note_intent", "r-intent-notes", {"intent": intent_m, "notes": "Restricted notes of the intent."})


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


for t, ps in RESTRICTED.items():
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


for t, id_ in (("request", req_id), ("hold", hold_unit), ("question", q_user), ("unit", notes_u), ("intent", intent_m)):
    plain = list(fields_of_answer(ok(["get"], body={"id": id_})["result"]))
    exported = list(fields_of_answer(ok(["get"], body={"id": id_, "export": True})["result"]))
    assert plain and exported, (t, id_)
    assert all(p in plain[-1] for p in RESTRICTED[t]), (t, plain[-1])
    assert not any(p in f for f in exported for p in RESTRICTED[t]), (t, exported)
refused(["search"], "restricted_property_in_export",
        body={"object_type": "hold", "where": {"eq": ["effect", "dispatch"]}, "export": True})
refused(["log"], "export_forbidden_on_log", body={"action_type": "set_hold", "parameters": True, "export": True})

# 21. work@45: an install and a hold lift keep the role that applied the act. lift_hold writes `role` from
# $actor.role with role_from `rule`; carry_hold_role refuses a hold that keeps a role and a hold not lifted;
# sql_owner_words classes every hold lift (needs_word unless the role is deliver) and keeps its version 33 keys.
# (No install is started here: its target is an installed file of the host's index.)
def fields_of(ident):
    got = ok(["get"], body={"id": ident})["result"]["objects"][0]["observations"][-1]["fields"]
    return {k: v.get("value") for k, v in got.items()}


# Two holds are lifted above, both as `lead` with a word: hold_u (section 7) and hold_unit (section 19).
for lifted in (hold_u, hold_unit):
    lifted_fields = fields_of(lifted)
    assert lifted_fields["role"] == "lead" and lifted_fields["role_from"] == "rule", lifted_fields
words_45 = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "lead")
assert [r for r in words_45 if r["measure"] == "holds_lifted_by_class"] == [
    {"count": 2, "key": "needs_word/with_word/rule", "measure": "holds_lifted_by_class"}], words_45
V33 = ("words", "holds_lifted", "installs_by_word")
assert [r for r in words_45 if r["measure"] in V33] == [
    {"count": 2, "key": "with_word", "measure": "holds_lifted"}, {"count": 2, "key": "hold_lift/used", "measure": "words"}], words_45
assert not [r for r in words_45 if r["measure"] == "installs_by_class"], words_45
# `class` narrows the two class measures only.
words_need = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z", "class": "needs_word"}, "lead")
assert words_need == words_45, (words_need, words_45)
words_none = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z", "class": "no_word_needed"}, "lead")
assert words_none == [r for r in words_45 if r["measure"] in V33], words_none


def carry_refused(rid, params, failed):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed=failed,
            body={"action_type": "carry_hold_role", "request_id": rid, "agent": "rehearsal", "session": "rehearsal-migrate",
                  "role": "deliver", "parameters": params})


carry_refused("carry-kept", {"hold": hold_u, "role": "watch"}, "role_kept")
hold_45 = created(apply("set_hold", "hold-45", {"subject": host_id, "effect": "rehearsal-45", "until": "rehearsal"}), "hold")
carry_refused("carry-active", {"hold": hold_45, "role": "lead"}, "hold_not_lifted")

# The migration from version 44: a store at the schema without the additions of version 45 (derived from this file and
# held to it below) lifts a hold, which keeps no role. `ont schema plan` of version 45 over it is not breaking and
# touches no head; after `schema install`, `ontology/migrate <store> 44 45` carries the role the action log keeps for
# the lift_hold apply (applied as deliver, role_from `log`), leaves an active hold as it is, changes nothing on a
# second run.
before = before_45(schema_45)
assert "$actor.role" not in json.dumps(before) and "role_from" not in json.dumps(before)
BEFORE = STORE.parent / "work44.schema.json"
before_text = json.dumps(before, indent=1, ensure_ascii=False) + "\n"
# The bytes of version 44 that ontology/README.md pins.
assert hashlib.sha256(before_text.encode()).hexdigest() == "7605ce89e74225b579d99dbb82baf7c798d42de97a3c33eb358f118b28fd7f96"
BEFORE.write_text(before_text, encoding="utf-8")
STORE = STORE.parent / "store44"
STORE.mkdir(mode=0o700)
(STORE / "roles.json").write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
(STORE / "roles.json").chmod(0o644)
assert ok(["schema", "install", str(BEFORE)])["result"]["version"] == 44
apply("declare_host", "m-host", {"host": host_id, "node": "pc-tailnet", "machine": "linux-x86_64"})
m_lifted = created(apply("set_hold", "m-hold-lifted", {"subject": host_id, "effect": "migrate-lifted", "until": "rehearsal"}), "hold")
m_active = created(apply("set_hold", "m-hold-active", {"subject": host_id, "effect": "migrate-active", "until": "rehearsal"}), "hold")
m_req = created(apply("record_request", "m-req", dict(req_p, words="Lift the migrated hold.", record="/tmp/rehearsal.jsonl", said_at=utc(NOW + 5))), "request")
m_word = created(apply("grant_owner_word", "m-word", {"request": m_req, "act_class": "hold_lift", "hold": m_lifted}), "owner_word")
apply("lift_hold", "m-lift", {"hold": m_lifted, "reason": "done", "owner_word": m_word})
assert "role" not in fields_of(m_lifted), fields_of(m_lifted)

plan_45 = ok(["schema", "plan", str(SCHEMA_45)])
assert plan_45["breaking"] is False and plan_45["uncovered"] == [], plan_45
assert all(c["heads"] == 0 and c["breaking"] is False for c in plan_45["changes"]), plan_45
pointers = {c["pointer"] for c in plan_45["changes"]}
for added in ("/value_types/role_source", "/value_types/word_class", "/action_types/carry_hold_role", "/action_types/carry_install_role",
              "/object_types/hold/properties/role", "/object_types/hold/properties/role_from",
              "/object_types/install/properties/role", "/object_types/install/properties/role_from"):
    assert added in pointers, (added, plan_45)
assert ok(["schema", "install", str(SCHEMA_45)])["result"]["version"] == 45


def migrate(before_v, after_v):
    p = subprocess.run([sys.executable, "-I", "-B", str(REPO / "ontology" / "migrate"), str(STORE), str(before_v), str(after_v)],
                       text=True, capture_output=True, env=dict(BASE_ENV, ONT_BIN=ONT), timeout=300)
    lines = p.stdout.strip().splitlines()
    assert lines, f"migrate {before_v} {after_v}: rc={p.returncode} err={p.stderr!r}"
    return p.returncode, json.loads(lines[-1]), p.stderr


assert migrate(44, 45)[:2] == (0, {"carried": 1, "already": 0, "without_role": 0}), migrate
m_fields = fields_of(m_lifted)
assert m_fields["role"] == "lead" and m_fields["role_from"] == "log", m_fields
assert "role" not in fields_of(m_active), fields_of(m_active)
assert migrate(44, 45)[:2] == (0, {"carried": 0, "already": 1, "without_role": 0})
carry_refused("m-carry-again", {"hold": m_lifted, "role": "watch"}, "role_kept")
m_words = fn("sql_owner_words", {"since": "2026-01-01T00:00:00Z", "until": "2027-01-01T00:00:00Z"}, "lead")
assert {"count": 1, "key": "with_word", "measure": "holds_lifted"} in m_words, m_words
assert [r for r in m_words if r["measure"] == "holds_lifted_by_class"] == [
    {"count": 1, "key": "needs_word/with_word/log", "measure": "holds_lifted_by_class"}], m_words


# 22. work@46: the object types session_event, release_plan and disposition, their links, the actions that recorded
# them, the function sql_release_plans and the value types only they used are removed; nothing applied them. Over the
# store above (version 45, no head of a removed type), `ont schema plan` of version 46 is breaking, each removal
# touches no head and none is uncovered; the install is refused without an accepting request and done with one;
# `ontology/migrate <store> 45 46` carries nothing; sql_stop_disposition answers as before.
REMOVED_POINTERS = sorted("/%s/%s" % (member, name) for member, _, name, _ in REMOVED_46)
plan_46 = ok(["schema", "plan", str(SCHEMA_46)])
assert plan_46["breaking"] is True and plan_46["uncovered"] == [], plan_46
removals = [c for c in plan_46["changes"] if c["kind"] == "removed"]
assert sorted(c["pointer"] for c in removals) == REMOVED_POINTERS, plan_46
assert all(c["breaking"] is True and c["heads"] == 0 and c["keys"] == [] and c["migration"] is None for c in removals), plan_46
assert [c["pointer"] for c in plan_46["changes"] if c["kind"] != "removed"] == ["/grants"], plan_46
print("work@45 -> work@46 plan: %d removed, breaking: yes, uncovered: 0, plan_sha256: %s"
      % (len(removals), plan_46["plan_sha256"]))
refused(["schema", "install", str(SCHEMA_46)], "plan_not_accepted")
inst_46 = ok(["schema", "install", str(SCHEMA_46), "--accepted-by", "rehearsal-46"])["result"]
assert inst_46["version"] == 46 and inst_46["breaking"] is True and inst_46["accepted_by"] == "rehearsal-46", inst_46
assert inst_46["plan_sha256"] == plan_46["plan_sha256"], inst_46
assert migrate(45, 46)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 46
# A describe of a name the schema lacks answers no entry of its kind (as one the reader may not read).
for kind, names in (("object_type", ("session_event", "release_plan", "disposition")),
                    ("action_type", ("record_session_event", "record_release_plan", "record_disposition")),
                    ("function", ("sql_release_plans",))):
    for name in names:
        assert ok(["describe"], body={kind: name})["result"][kind + "s"] == [], (kind, name)
kept_46 = ok(["describe"], body={"function": "sql_stop_disposition"})["result"]["functions"]
assert [f["name"] for f in kept_46] == ["sql_stop_disposition"], kept_46
refused(["fn", "sql_release_plans"], "unknown_function", body={"parameters": {}}, role_env="deliver")
sd_46 = fn("sql_stop_disposition", {"unit": "absent"}, "deliver")
assert sd_46["unit_key"] == "absent" and sd_46["unit_state"] == "missing", sd_46

# 23. work@47: the approval packet of a unit (approval_packet_at and approval_packet_digest, by record_approval_packet)
# and sql_wave_exceptions, what in one wave waits for its Lead. Over the store above (version 46), `ont schema plan` of
# version 47 adds the two properties, the action, the function, the view and the grants and is not breaking; `ontology/migrate
# <store> 46 47` carries nothing. A wave of the intent with a stopped unit, a unit an amendment
# took back from a stop, a ready unit on `start failed` and one on a slot, a guarded accepted head without and with a
# packet, an accepted effect whose head is not guarded and an open question with a due_at: each in its row, the ready
# one after 30 minutes and the question past its due_at only; a blocked wave lists nothing. waves_of_intent renders
# the wave of the intent.
plan_47 = ok(["schema", "plan", str(SCHEMA_47)])
assert plan_47["breaking"] is False and plan_47["uncovered"] == [], plan_47
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_47["changes"]), plan_47
pointers_47 = {c["pointer"] for c in plan_47["changes"]}
for added in ("/object_types/unit/properties/approval_packet_at", "/object_types/unit/properties/approval_packet_digest",
              "/action_types/record_approval_packet", "/functions/sql_wave_exceptions", "/views/waves_of_intent", "/grants"):
    assert added in pointers_47, (added, plan_47)
inst_47 = ok(["schema", "install", str(SCHEMA_47)])["result"]
assert inst_47["version"] == 47 and inst_47["breaking"] is False, inst_47
assert migrate(46, 47)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 47

req_id = created(apply("record_request", "x-req", dict(req_p, words="Rehearse version 47.")), "request")
intent_x, _ = owing_intent("rehearsal-v47")
order_x = created(apply("record_request", "x-order", dict(req_p, words="Lead wave 7.")), "request")
wave_x = oid("wave", "rehearsal-7")
apply("open_wave", "x-open", dict(open_p, wave=wave_x, intent=intent_x, number=7, design_heading="Wave 7", by=order_x))
apply("take_wave", "x-take", {"wave": wave_x, "intent": intent_x, "session": "rehearsal-lead", "lease_until": utc(NOW + 7200), "by": order_x})


def wave_unit(key, cls="plain", running=True, wave_n=7):
    u = oid("unit", key)
    apply("add_unit", key + "-add", {"unit": u, "lane": "objective", "class": cls, "intent": intent_x, "objective": "A unit of wave 7.", "use": "rehearsal",
                                     "wave": wave_n, "repository": "owner/repo", "write_set": ["src/" + key + "/**"],
                                     "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier})
    apply("ready_unit", key + "-ready", {"unit": u, "intent": intent_x})
    if running:
        apply("start_unit", key + "-start", {"unit": u, "intent": intent_x}, role="dispatch")
    return u


def accepted_unit(key, cls, guarded, wave_n=7):
    u = wave_unit(key, cls, wave_n=wave_n)
    apply("record_head", key + "-head", {"unit": u, "head": head_sha, "writers": ["rehearsal-writer"], "guarded": guarded}, role="dispatch")
    rev = created(apply("start_unit_review", key + "-rev", {"kind": "packet", "head": head_sha, "model": "fixture-model", "effort": "high",
                                                            "prompt": "/tmp/" + key + ".md", "prompt_sha256": "d" * 64, "unit": u, "round": 1}, role="dispatch"), "review")
    apply("close_unit_review", key + "-rev-close", {"review": rev, "verdict": "accept", "report": "/tmp/" + key + "-r.md", "report_sha256": "e" * 64,
                                                    "session": "rehearsal-reviewer", "unit": u}, role="dispatch")
    apply("accept_unit", key + "-acc", {"unit": u, "head": head_sha}, role="dispatch")
    return u


def exceptions(wave_key, now):
    rc, out = ont_raw(["fn", "sql_wave_exceptions"], body={"parameters": {"wave": wave_key}}, now=now, role_env="lead")
    assert rc == 0 and out.get("function") == "sql_wave_exceptions", out
    return [(r["kind"], r["subject"], r["detail"]) for r in out["answer"]]


x_ready = wave_unit("x-ready", running=False)
apply("note_unit_wait", "x-ready-wait", {"unit": x_ready, "waits_on": "start failed"}, role="dispatch")
x_slot = wave_unit("x-slot", running=False)
apply("note_unit_wait", "x-slot-wait", {"unit": x_slot, "waits_on": "slots 1/1"}, role="dispatch")
x_stop = wave_unit("x-stop")
apply("stop_unit", "x-stop-stop", {"unit": x_stop, "cause": "failed_check", "detail": "The check failed."})
x_amend = wave_unit("x-amend")
apply("stop_unit", "x-amend-stop", {"unit": x_amend, "cause": "token_ceiling", "detail": "The ceiling."})
apply("amend_unit", "x-amend-amend", {"unit": x_amend, "objective": "A unit of wave 7, amended.", "page_digest": "c" * 64})
wave_unit("x-other", wave_n=8)
apply("stop_unit", "x-other-stop", {"unit": oid("unit", "x-other"), "cause": "failed_check", "detail": "Another wave."})
x_guard = accepted_unit("x-guard", "plain", True)
x_effect = accepted_unit("x-effect", "effect", False)
lead_refused("record_approval_packet", "x-packet-stopped", {"unit": x_stop, "digest": "f" * 64}, "unit_not_accepted")
due = utc(NOW + 1200)
apply("ask_question", "x-ask", {"question": oid("question", "x-q"), "wave": wave_x, "from": "rehearsal-lead", "to": "user",
                                "class": "decision", "text": "Merge wave 7?", "due_at": due})

base_rows = [("amended_after_stop", "x-amend", "token_ceiling"), ("effect_unguarded", "x-effect", head_sha),
             ("packet_missing", "x-guard", head_sha), ("stopped", "x-stop", "failed_check")]
assert exceptions("rehearsal-7", NOW) == base_rows, exceptions("rehearsal-7", NOW)
late = sorted(base_rows + [("question_due", "x-q", due), ("ready_waiting", "x-ready", "start failed")])
assert exceptions("rehearsal-7", NOW + 3600) == late, exceptions("rehearsal-7", NOW + 3600)
apply("record_approval_packet", "x-packet", {"unit": x_guard, "digest": "f" * 64})
x_fields = fields_of(x_guard)
assert x_fields["approval_packet_digest"] == "f" * 64 and x_fields["approval_packet_at"] == utc(), x_fields
packed = [("approve", "x-guard", "f" * 64) if r[0] == "packet_missing" else r for r in base_rows]
assert exceptions("rehearsal-7", NOW) == sorted(packed), exceptions("rehearsal-7", NOW)
assert exceptions("absent", NOW) == []
# The view waves_of_intent: the waves of one intent by number, as `ap` finds the wave of a unit without wave_ref.
v_waves = ok(["render"], body={"view": "waves_of_intent", "args": {"intent": "rehearsal-v47"}}, role_env="lead")
v_waves = v_waves.get("result", v_waves)
assert v_waves["rows"] == 1 and "| rehearsal-7 | 7 | running |" in v_waves["markdown"], v_waves
apply("block_wave", "x-block", {"wave": wave_x, "reason": "Waits for the user."})
assert exceptions("rehearsal-7", NOW + 3600) == []

# 24. work@48: the role dispatch gains ready_unit, so `ap work` readies the drafts of a compiled wave without a Lead
# (specs/ap/work.md R30); it gains neither add_unit nor approve_unit. Over the store above (version 47), `ont schema plan`
# of version 48 changes /grants only and is not breaking; `ontology/migrate <store> 47 48` carries nothing. As
# dispatch, ready_unit readies a draft of the wave; add_unit and approve_unit are refused not_granted.
plan_48 = ok(["schema", "plan", str(SCHEMA_48)])
assert plan_48["breaking"] is False and plan_48["uncovered"] == [], plan_48
assert [c["pointer"] for c in plan_48["changes"]] == ["/grants"], plan_48
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_48["changes"]), plan_48
inst_48 = ok(["schema", "install", str(SCHEMA_48)])["result"]
assert inst_48["version"] == 48 and inst_48["breaking"] is False, inst_48
assert migrate(47, 48)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 48
dispatch_grant = next(g for g in schema["grants"] if g.get("role") == "dispatch")
assert "ready_unit" in dispatch_grant["actions"] and not {"add_unit", "approve_unit"} & set(dispatch_grant["actions"]), dispatch_grant

y_draft = oid("unit", "y-draft")
apply("add_unit", "y-draft-add", {"unit": y_draft, "lane": "objective", "class": "plain", "intent": intent_x, "objective": "A unit of wave 8.", "use": "rehearsal",
                                  "wave": 8, "repository": "owner/repo", "write_set": ["src/y-draft/**"],
                                  "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier})
apply("ready_unit", "y-draft-ready", {"unit": y_draft, "intent": intent_x}, role="dispatch")
assert fields_of(y_draft)["state"] == "ready", fields_of(y_draft)
if os.geteuid() == 0:
    for action, rid, params in (
            ("add_unit", "y-add-dispatch", {"unit": oid("unit", "y-other"), "lane": "small", "class": "plain", "objective": "Not added.",
                                            "repository": "owner/repo", "write_set": ["src/y-other/**"],
                                            "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier}),
            ("approve_unit", "y-approve-dispatch", {"unit": y_draft, "head": head_sha})):
        refused(["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(),
                body={"action_type": action, "request_id": rid, "agent": "rehearsal", "session": "rehearsal-dispatch",
                      "role": "dispatch", "parameters": params})
else:
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("rehearsal-actor-role\n")

# 25. work@49: the value type model_family gains `dependabot`, the author family `ap review start` records for a
# Dependabot pull request (the unit wd-dependabot-admission); no model maps to it. Over the store above (version 48),
# `ont schema plan` of version 49 names the value type only, at 0 heads, and is not breaking; the rows read the same
# after the install, `ontology/migrate <store> 48 49` carries nothing. A review recorded with
# author_family `dependabot` and family `openai` passes request_merge's review_same_family; a family value the schema
# does not hold is still refused, as either family.
plan_49 = ok(["schema", "plan", str(SCHEMA_49)])
assert plan_49["breaking"] is False and plan_49["uncovered"] == [], plan_49
assert [c["pointer"] for c in plan_49["changes"]] == ["/value_types/model_family"], plan_49
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_49["changes"]), plan_49
rows_48 = {k: fields_of(oid("unit", k)) for k in ("y-draft",)}
inst_49 = ok(["schema", "install", str(SCHEMA_49)])["result"]
assert inst_49["version"] == 49 and inst_49["breaking"] is False, inst_49
assert migrate(48, 49)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 49
assert {k: fields_of(oid("unit", k)) for k in rows_48} == rows_48, rows_48
assert schema["value_types"]["model_family"]["enum"] == ["anthropic", "google", "openai", "dependabot"], schema["value_types"]["model_family"]

apply("declare_trunk", "dep-trunk", {"trunk": trunk_id, "repository": "owner/repo", "branch": "main", "tip": base_sha})
for i, family in enumerate(["openai", "anthropic"]):
    tag, pr, head = f"dep-{i}", 490 + i, f"{0xdeb000 + i:040x}"
    rev = admission_review(tag, pr, head, family, "dependabot", None)
    got = fields_of(rev)
    assert (got["author_family"], got["family"]) == ("dependabot", family), got
    made = created(apply("request_merge", f"{tag}-mreq", merge_body(tag, pr, head, rev)["parameters"]), "merge")
    assert made["object_type"] == "merge", (tag, made)
for i, (family, author_family) in enumerate([("openai", "bot"), ("bot", "dependabot")]):
    refused(["action", "apply", "--client", "rehearsal"], "invalid_parameter", now=tick(),
            body={"action_type": "start_unit_review", "request_id": f"dep-bad-{i}", "agent": "rehearsal",
                  "session": "rehearsal-dispatch", "role": "dispatch",
                  "parameters": {"kind": "packet", "repository": "owner/repo", "pull_request": 495 + i,
                                 "head": f"{0xdeb100 + i:040x}", "model": "fixture-model", "effort": "high",
                                 "prompt": f"/tmp/dep-bad-{i}.md", "prompt_sha256": "d" * 64, "round": 1,
                                 "family": family, "author_family": author_family}})

# 26. work@50: the role design_lead; record_decision names a wave or an intent, and as design_lead records only a
# departure or a choice where the design is silent; open_wave takes the handover of a wave (selector, mode, line,
# close_bar, stop_condition, baseline, write_paths, first_units) in bounds, refuses a mode that disagrees with
# plan_digest, and refuses wave_over_cap past the cap of its class (sql_wave_cap_room: platform standing 2, platform
# compiled 1, domain 1, counting the waves not done with a unit ready or running, blocked ones too) and
# wave_paths_overlap on paths an active wave holds; ready_unit, resume_unit and reopen_unit that would make an idle wave
# active are refused by the same two rules. Over the store above (version 49), `ont schema plan` of this file adds
# members and is not breaking; no wave gains a member it did not have; `ontology/migrate <store> 49 50` carries nothing.
plan_50 = ok(["schema", "plan", str(SCHEMA)])
assert plan_50["breaking"] is False and plan_50["uncovered"] == [], plan_50
assert all(c["breaking"] is False for c in plan_50["changes"]), plan_50
pointers_50 = {c["pointer"] for c in plan_50["changes"]}
for added in (["/value_types/" + n for n in ("wave_mode", "wave_line", "wave_selector")]
              + ["/object_types/wave/properties/" + n for n in HANDOVER_50] + ["/object_types/decision/properties/intent"]
              + ["/functions/" + n for n in ADDED_50] + ["/action_types/" + n for n in CODES_50] + ["/grants"]):
    assert added in pointers_50, (added, plan_50)
rows_49 = {k: fields_of(oid("unit", k)) for k in ("x-ready", "x-stop", "y-draft")}
SCHEMA_50 = STORE.parent / "work50.schema.json"
SCHEMA_50.write_text(json.dumps(schema_50, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")
inst_only_50 = ok(["schema", "install", str(SCHEMA_50)])["result"]
assert inst_only_50["version"] == 50 and inst_only_50["breaking"] is False, inst_only_50
SCHEMA_51 = STORE.parent / "work51.schema.json"
SCHEMA_51.write_text(schema_51_text, encoding="utf-8")
plan_51 = ok(["schema", "plan", str(SCHEMA_51)])
assert plan_51["from"]["version"] == 50 and plan_51["to"]["version"] == 51 and plan_51["breaking"] is False and plan_51["uncovered"] == [], plan_51
inst_50 = ok(["schema", "install", str(SCHEMA_51)])["result"]
assert inst_50["version"] == 51 and inst_50["breaking"] is False, inst_50
assert migrate(49, 50)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert migrate(50, 51)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 51
SCHEMA_52 = STORE.parent / "work52.schema.json"
SCHEMA_52.write_text(schema_52_text, encoding="utf-8")
plan_52 = ok(["schema", "plan", str(SCHEMA_52)])
assert plan_52["from"]["version"] == 51 and plan_52["to"]["version"] == 52 and plan_52["breaking"] is False and plan_52["uncovered"] == [], plan_52
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_52["changes"]), plan_52
inst_52 = ok(["schema", "install", str(SCHEMA_52)])["result"]
assert inst_52["version"] == 52 and inst_52["breaking"] is False, inst_52
assert migrate(51, 52)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 52
SCHEMA_53 = STORE.parent / "work53.schema.json"
SCHEMA_53.write_text(schema_53_text, encoding="utf-8")
plan_53 = ok(["schema", "plan", str(SCHEMA_53)])
assert plan_53["from"]["version"] == 52 and plan_53["to"]["version"] == 53 and plan_53["breaking"] is False and plan_53["uncovered"] == [], plan_53
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_53["changes"]), plan_53
inst_53 = ok(["schema", "install", str(SCHEMA_53)])["result"]
assert inst_53["version"] == 53 and inst_53["breaking"] is False, inst_53
assert migrate(52, 53)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 53
SCHEMA_54 = STORE.parent / "work54.schema.json"
SCHEMA_54.write_text(schema_54_text, encoding="utf-8")
plan_54 = ok(["schema", "plan", str(SCHEMA_54)])
assert plan_54["from"]["version"] == 53 and plan_54["to"]["version"] == 54 and plan_54["breaking"] is False and plan_54["uncovered"] == [], plan_54
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_54["changes"]), plan_54
inst_54 = ok(["schema", "install", str(SCHEMA_54)])["result"]
assert inst_54["version"] == 54 and inst_54["breaking"] is False, inst_54
assert migrate(53, 54)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 54
SCHEMA_55 = STORE.parent / "work55.schema.json"
SCHEMA_55.write_text(schema_55_text, encoding="utf-8")
plan_55 = ok(["schema", "plan", str(SCHEMA_55)])
assert plan_55["from"]["version"] == 54 and plan_55["to"]["version"] == 55 and plan_55["breaking"] is False and plan_55["uncovered"] == [], plan_55
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_55["changes"]), plan_55
inst_55 = ok(["schema", "install", str(SCHEMA_55)])["result"]
assert inst_55["version"] == 55 and inst_55["breaking"] is False, inst_55
assert migrate(54, 55)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 55
SCHEMA_56 = STORE.parent / "work56.schema.json"
SCHEMA_56.write_text(schema_56_text, encoding="utf-8")
plan_56 = ok(["schema", "plan", str(SCHEMA_56)])
assert plan_56["from"]["version"] == 55 and plan_56["to"]["version"] == 56 and plan_56["breaking"] is False and plan_56["uncovered"] == [], plan_56
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_56["changes"]), plan_56
inst_56 = ok(["schema", "install", str(SCHEMA_56)])["result"]
assert inst_56["version"] == 56 and inst_56["breaking"] is False, inst_56
assert migrate(55, 56)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert ok(["describe"])["schema"]["work"]["version"] == 56
plan_58 = ok(["schema", "plan", str(SCHEMA)])
assert plan_58["from"]["version"] == 56 and plan_58["to"]["version"] == 59 and plan_58["breaking"] is False and plan_58["uncovered"] == [], plan_58
assert all(c["breaking"] is False and c["heads"] == 0 for c in plan_58["changes"]), plan_58
inst_58 = ok(["schema", "install", str(SCHEMA)])["result"]
assert inst_58["version"] == 59 and inst_58["breaking"] is False, inst_58
assert migrate(56, 57)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert migrate(57, 58)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert migrate(58, 59)[:2] == (0, {"carried": 0, "already": 0, "without_role": 0})
assert migrate(59, 60)[:2] == (2, {"status": "unknown_pair"})
assert ok(["describe"])["schema"]["work"]["version"] == 59
assert {k: fields_of(oid("unit", k)) for k in rows_49} == rows_49, rows_49
assert not set(HANDOVER_50) & set(fields_of(wave_x)), fields_of(wave_x)

# The grant of design_lead: questions, findings, record_decision and v51 design functions; never a unit or a wave act.
dl = next(g for g in schema["grants"] if g.get("role") == "design_lead")
assert dl["actions"] == ["answer_question", "ask_question", "open_finding", "plan_finding_as_intent", "record_decision",
                         "see_finding_again", "withdraw_question"], dl
assert dl["functions"] == ["sql_design_amendments", "sql_design_depth", "sql_design_depth_level", "sql_design_forest",
                           "sql_design_ledger", "sql_open_questions", "sql_open_sessions", "sql_write_set_overlap"], dl
assert "design_lead" in all_roles, all_roles


def as_role(role, action, rid, params, code, failed=None):
    refused(["action", "apply", "--client", "rehearsal"], code, now=tick(), failed=failed,
            body={"action_type": action, "request_id": rid, "agent": "rehearsal", "session": "rehearsal-" + role,
                  "role": role, "parameters": params})


# The cap of each class, read once: rehearsal-7 is blocked and has ready units, so it is active and platform standing
# (no line, no plan_digest).
assert fn("sql_wave_cap_room", {"mode": "compiled", "line": "platform"}, None) == 1
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "platform"}, None) == 1
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "domain"}, "design_lead") == 1
assert fn("sql_wave_cap_room", {}, None) == 1


def esc(text):
    for a, b in (("\\", "\\\\"), ("|", "\\|"), ("\r\n", " "), ("\r", " "), ("\n", " "), ("<!--", "<\\!--"), ("-->", "--\\>")):
        text = text.replace(a, b)
    return text


def handover_bytes(p):
    return sum(len(esc(", ".join(p[k]) if isinstance(p[k], list) else p[k]).encode()) for k in HANDOVER_50)


def wave_p(key, number, paths, mode="standing", line="platform", **extra):
    p = dict(open_p, wave=oid("wave", key), intent=intent_x, number=number, design_heading="Wave %d" % number, by=order_x,
             **handover(key, paths, mode, line))
    if mode == "compiled":
        p["plan_digest"] = "b" * 64
    p.update(extra)
    return p


odd = dict(handover("rehearsal-odd", ["a/**", "b"]), close_bar="x|y\\z é", stop_condition="<!--a-->", baseline="l1\r\nl2\nl3")
assert fn("sql_handover_bytes", odd, None) == handover_bytes(odd) > sum(len(", ".join(v) if isinstance(v, list) else v) for v in odd.values())

# Each member is required, each text is at most 500 bytes, selector, mode and line hold their forms.
good = wave_p("rehearsal-p1", 21, ["src/p1/**"])
for member in HANDOVER_50:
    as_role("lead", "open_wave", "p-miss-" + member, {k: v for k, v in good.items() if k != member}, "invalid_parameter")
for member in ("close_bar", "stop_condition", "baseline"):
    as_role("lead", "open_wave", "p-long-" + member, dict(good, **{member: "x" * 501}), "invalid_parameter")
for member, value in (("selector", "rehearsal p1"), ("selector", "r|1"), ("selector", "r" * 81), ("selector", ""),
                      ("mode", "rolling"), ("line", "both"), ("write_paths", ["/abs/**"]), ("first_units", [""])):
    as_role("lead", "open_wave", "p-form-%s-%d" % (member, len(str(value))), dict(good, **{member: value}), "invalid_parameter")
lead_refused("open_wave", "p-key-differs", dict(good, selector="rehearsal-p9"), "selector_differs")
lead_refused("open_wave", "p-mode-compiled", dict(good, mode="compiled"), "mode_disagrees_plan")
lead_refused("open_wave", "p-mode-standing", dict(good, plan_digest="b" * 64), "mode_disagrees_plan")

# The bounds: 10 write paths of 120 bytes, 8 first units of 80 bytes and 500-byte texts open (3,400 bytes of handover);
# one more of each, or texts that escape past 3,600 bytes, are refused.
paths = [("src/p4/%02d/" % i).ljust(120, "x") for i in range(10)]
firsts = [("p4-u%d-" % i).ljust(80, "x") for i in range(8)]
bound = wave_p("rehearsal-p4", 24, paths, first_units=firsts, close_bar="c" * 500, stop_condition="s" * 500, baseline="b" * 500)
lead_refused("open_wave", "p-paths-many", dict(bound, write_paths=paths + ["src/p4/10/x"]), "write_paths_too_many")
lead_refused("open_wave", "p-path-long", dict(bound, write_paths=paths[:9] + [paths[9] + "x"]), "write_path_too_long")
lead_refused("open_wave", "p-firsts-many", dict(bound, first_units=firsts + ["p4-u8"]), "first_units_too_many")
lead_refused("open_wave", "p-first-long", dict(bound, first_units=firsts[:7] + [firsts[7] + "x"]), "first_unit_too_long")
escaped = dict(bound, close_bar="|" * 500)
assert handover_bytes(escaped) == 3900 and fn("sql_handover_bytes", {k: escaped[k] for k in HANDOVER_50}, None) == 3900
lead_refused("open_wave", "p-handover", escaped, "handover_too_large")
assert handover_bytes(bound) == 3400 and fn("sql_handover_bytes", {k: bound[k] for k in HANDOVER_50}, None) == 3400
apply("open_wave", "p4-open", bound)
p4 = fields_of(oid("wave", "rehearsal-p4"))
assert (p4["selector"], p4["mode"], p4["line"], p4["write_paths"], p4["first_units"]) == ("rehearsal-p4", "standing", "platform", paths, firsts), p4

# Three idle standing waves open beside the active rehearsal-7: opening makes no wave active.
apply("open_wave", "p1-open", good)
apply("open_wave", "p2-open", wave_p("rehearsal-p2", 22, ["src/p2/**"]))
apply("open_wave", "p5-open", wave_p("rehearsal-p5", 25, ["src/p1/deep/**"]))
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "platform"}, None) == 1

# rehearsal-p2 holds a stopped unit, an accepted unit and a draft, and goes idle; rehearsal-p1 turns active (2 of 2).
p2_stop = wave_unit("p2-stop", wave_n=22)
apply("stop_unit", "p2-stop-stop", {"unit": p2_stop, "cause": "failed_check", "detail": "The check failed."})
p2_acc = accepted_unit("p2-acc", "plain", False, wave_n=22)
p2_draft = oid("unit", "p2-draft")
apply("add_unit", "p2-draft-add", {"unit": p2_draft, "lane": "objective", "class": "plain", "intent": intent_x, "objective": "A draft of p2.", "use": "rehearsal",
                                   "wave": 22, "repository": "owner/repo", "write_set": ["src/p2-draft/**"],
                                   "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier})
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "platform"}, None) == 1
wave_unit("p1-a", running=False, wave_n=21)
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "platform"}, None) == 0
assert fn("sql_wave_cap_room", {"unit": oid("unit", "p2-draft")}, None) == 0
lead_refused("ready_unit", "p2-draft-ready", {"unit": p2_draft, "intent": intent_x}, "wave_over_cap")
as_role("dispatch", "ready_unit", "p2-draft-ready-dispatch", {"unit": p2_draft, "intent": intent_x}, "submission_criteria", "wave_over_cap")
lead_refused("resume_unit", "p2-stop-resume", {"unit": p2_stop, "intent": intent_x}, "wave_over_cap")
lead_refused("reopen_unit", "p2-acc-reopen", {"unit": p2_acc, "cause": "A late finding.", "intent": intent_x}, "wave_over_cap")
lead_refused("open_wave", "p3-open", wave_p("rehearsal-p3", 23, ["src/p3/**"]), "wave_over_cap")
# A unit of a wave already active, or of no wave, readies at the cap.
wave_unit("p1-b", running=False, wave_n=21)

# Platform compiled: one active wave, its paths apart from those of an active wave.
lead_refused("open_wave", "c1-overlap", wave_p("rehearsal-c1", 31, ["src/p1/x.rs"], mode="compiled"), "wave_paths_overlap")
lead_refused("open_wave", "c1-overlap-glob", wave_p("rehearsal-c1", 31, ["src/**"], mode="compiled"), "wave_paths_overlap")
apply("open_wave", "c1-open", wave_p("rehearsal-c1", 31, ["src/c1/**"], mode="compiled"))
wave_unit("c1-a", running=False, wave_n=31)
assert fn("sql_wave_cap_room", {"mode": "compiled", "line": "platform"}, None) == 0
lead_refused("open_wave", "c2-open", wave_p("rehearsal-c2", 32, ["src/c2/**"], mode="compiled"), "wave_over_cap")

# Domain: one active wave, whatever its mode.
apply("open_wave", "d1-open", wave_p("rehearsal-d1", 41, ["dom/d1/**"], line="domain"))
wave_unit("d1-a", running=False, wave_n=41)
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "domain"}, None) == 0
lead_refused("open_wave", "d2-open", wave_p("rehearsal-d2", 42, ["dom/d2/**"], mode="compiled", line="domain"), "wave_over_cap")

# rehearsal-7 closes: room for one standing wave. A ready unit of rehearsal-p5 is refused on the paths of rehearsal-p1
# only; the stopped unit of rehearsal-p2 resumes and its accepted unit reopens in a wave active again.
apply("close_wave", "x-close", {"wave": wave_x, "reason": "Wave 7 ended."})
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "platform"}, None) == 1
p5_a = oid("unit", "p5-a")
apply("add_unit", "p5-a-add", {"unit": p5_a, "lane": "objective", "class": "plain", "intent": intent_x, "objective": "A unit of p5.", "use": "rehearsal",
                               "wave": 25, "repository": "owner/repo", "write_set": ["src/p1/deep/a.rs"],
                               "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier})
assert fn("sql_wave_paths_overlap", {"unit": p5_a}, None) == 1
rc, out = ont_raw(["action", "apply", "--client", "rehearsal"], now=tick(),
                  body={"action_type": "ready_unit", "request_id": "p5-a-ready", "agent": "rehearsal", "session": "rehearsal-lead",
                        "role": "lead", "parameters": {"unit": p5_a, "intent": intent_x}})
assert out.get("code") == "submission_criteria" and out.get("failed") == ["wave_paths_overlap"], out
apply("resume_unit", "p2-stop-resume-room", {"unit": p2_stop, "intent": intent_x})
apply("reopen_unit", "p2-acc-reopen-active", {"unit": p2_acc, "cause": "A late finding.", "intent": intent_x})
assert (fields_of(p2_stop)["state"], fields_of(p2_acc)["state"]) == ("running", "running")
assert fn("sql_wave_cap_room", {"mode": "standing", "line": "platform"}, None) == 0

# record_decision: exactly one of wave and intent, each existing; as design_lead a departure or a choice where silent only.
dec = {"kind": "choice_where_silent", "statement": "Take the second heading.", "reason": "The design is silent.",
       "basis": "the design", "session": "rehearsal-design"}
wave_p1 = oid("wave", "rehearsal-p1")
lead_refused("record_decision", "dec-both", dict(dec, decision=oid("decision", "dec-both"), wave=wave_p1, intent=intent_x), "wave_or_intent")
lead_refused("record_decision", "dec-none", dict(dec, decision=oid("decision", "dec-none")), "wave_or_intent")
lead_refused("record_decision", "dec-intent-absent", dict(dec, decision=oid("decision", "dec-ia"), intent=oid("intent", "absent")), "intent_unknown")
lead_refused("record_decision", "dec-wave-absent", dict(dec, decision=oid("decision", "dec-wa"), wave=oid("wave", "absent")), "wave_unknown")
apply("record_decision", "dec-intent", dict(dec, decision=oid("decision", "dec-intent"), intent=intent_x))
got = fields_of(oid("decision", "dec-intent"))
assert got["intent"]["native_key"] == "rehearsal-v47" and "wave" not in got, got
for kind in ("waive", "scope_split", "approval_with_reason"):
    as_role("design_lead", "record_decision", "dec-dl-" + kind, dict(dec, decision=oid("decision", "dec-dl-" + kind), wave=wave_p1, kind=kind),
            "submission_criteria", "kind_not_for_design_lead")
for kind in ("departure", "choice_where_silent"):
    apply("record_decision", "dec-dl-ok-" + kind, dict(dec, decision=oid("decision", "dec-dl-ok-" + kind), intent=intent_x, kind=kind), role="design_lead")
apply("record_decision", "dec-lead-waive", dict(dec, decision=oid("decision", "dec-lead-waive"), wave=wave_p1, kind="waive"))
apply("ask_question", "dl-ask", {"question": oid("question", "dl-q"), "wave": wave_p1, "from": "rehearsal-design", "to": "user",
                                 "class": "clarification", "text": "Which line?"}, role="design_lead")
assert fn("sql_write_set_overlap", {}, "design_lead") is not None
if os.geteuid() == 0:
    for action, params in (("add_unit", {"unit": oid("unit", "dl-u"), "lane": "small", "class": "plain", "objective": "Not added.",
                                         "repository": "owner/repo", "write_set": ["src/dl/**"],
                                         "acceptance": [{"check": "./check", "kind": "invariant"}], "implementer": tier, "verifier": tier}),
                           ("ready_unit", {"unit": p2_draft, "intent": intent_x}),
                           ("approve_unit", {"unit": p2_draft, "head": head_sha}),
                           ("approve_unit_by_policy", {"unit": p2_draft, "head": head_sha}),
                           ("name_lead", {"intent": intent_x, "session": "rehearsal-design", "by": order_x}),
                           ("open_wave", wave_p("rehearsal-dl", 51, ["src/dl/**"])),
                           ("take_wave", {"wave": wave_p1, "intent": intent_x, "session": "rehearsal-design", "lease_until": utc(NOW + 3600), "by": order_x}),
                           ("block_wave", {"wave": wave_p1, "reason": "Not mine."})):
        as_role("design_lead", action, "dl-" + action, params, "not_granted")
else:
    with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("rehearsal-actor-role\n")

# --- Version 51 (dmo-2-functions): forest, amendments, depth provenance, ledger, wave_handover, first_unit_form ---
import re as _re
_repo_dir = SCHEMA.parent.parent
with open(_repo_dir / "ontology" / "work.schema.json", encoding="utf-8") as sf:
    v51_schema = json.load(sf)
with open(_repo_dir / "host" / "etc" / "agent-platform" / "policy.json", encoding="utf-8") as pf:
    pol_guarded = set(json.load(pf)["units"]["approval"]["guarded"]) | {"engine/**", "ontology/**", "deploy/**"}

# Drift guard 1: sql_design_forest embeds sql_next_units SQL verbatim.
nu_sql = v51_schema["functions"]["sql_next_units"]["sql"]
assert nu_sql in v51_schema["functions"]["sql_design_forest"]["sql"], "sql_design_forest drifted from sql_next_units"

# Drift guard 2: policy.json guarded list ∪ {engine/**, ontology/**, deploy/**} ⊆ sql_design_depth's guarded JSON list.
depth_sql = v51_schema["functions"]["sql_design_depth"]["sql"]
m_guard = _re.search(r"json_each\('(\[.*?\])'\)", depth_sql)
assert m_guard, "guarded JSON list missing from sql_design_depth"
schema_guarded = set(json.loads(m_guard.group(1).replace("''", "'")))
assert pol_guarded.issubset(schema_guarded), f"guarded drift: missing {sorted(pol_guarded - schema_guarded)}"

# Depth boundary & guarded path tests (host/etc/agent-platform/policy.json, crates/**, specs/ap/review.md, docs/x.md, apostrophe path).
d_pol = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["host/etc/agent-platform/policy.json"]}, "design_lead")
assert d_pol["guarded"] == 1 and d_pol["level"] >= 2, d_pol
d_crates = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["crates/**"]}, "design_lead")
assert d_crates["guarded"] == 1 and d_crates["level"] >= 2, d_crates
d_rev = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["specs/ap/review.md"]}, "design_lead")
assert d_rev["guarded"] == 1 and d_rev["level"] >= 2, d_rev
d_doc = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["docs/x.md"]}, "design_lead")
assert d_doc["guarded"] == 0, d_doc
d_ap = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["docs/teacher's-guide.md"]}, "design_lead")
assert d_ap["level"] >= 1 and d_ap["guarded"] == 0, d_ap
assert fn("sql_design_depth_level", {"intent": intent_x, "intents": ["other"], "paths": ["docs/x.md"]}, "design_lead") == 0
d_m = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["docs/x.md"], "method": True}, "design_lead")
assert d_m["depth"] == "T3" and d_m["level"] == 3, d_m

# record_decision depth criteria (incomplete, not_proposed, not_owners, not_routed_here, fields_without_kind excludes request).
depth_req_base = {"kind": "depth", "statement": "Set depth.", "reason": "Verified.", "basis": "rehearsal", "session": "rehearsal-lead", "intent": intent_x}
lead_refused("record_decision", "dmo2-inc", dict(depth_req_base, decision=oid("decision", "dmo2-inc"), depth="T2"), "depth_incomplete")
lead_refused("record_decision", "dmo2-np", dict(depth_req_base, decision=oid("decision", "dmo2-np"), depth="T2", proposed_depth="T1", request=order_x,
                                                 depth_intents=["rehearsal-v47"], depth_paths=["docs/x.md"], depth_method=True), "depth_not_proposed")
# Passing depth without optional depth_method: first confirm unrouted request is refused depth_request_not_routed_here,
# then route a verified owner request to intent_x and verify apply succeeds when proposed_depth matches computed depth.
d_nom = fn("sql_design_depth", {"intent": "rehearsal-v47", "intents": ["rehearsal-v47"], "paths": ["host/etc/agent-platform/policy.json"]}, "design_lead")
lead_refused("record_decision", "dmo2-unrouted", dict(depth_req_base, decision=oid("decision", "dmo2-unrouted"), depth=d_nom["depth"], proposed_depth=d_nom["depth"],
                                                       request=order_x, depth_intents=["rehearsal-v47"], depth_paths=["host/etc/agent-platform/policy.json"]),
             "depth_request_not_routed_here")
dmo2_order = created(apply("record_request", "dmo2-req-rec", {"words": "Depth confirmed for rehearsal.", "words_verified": True,
                                                               "record": "rehearsal", "reading": "Depth confirmed.", "kind": "order", "topic": "rehearsal-v47",
                                                               "said_at": utc(NOW), "session": "rehearsal-lead", "runtime": "claude"}), "request")
apply("route_request", "dmo2-req-rt", {"request": dmo2_order, "subject": intent_x})
apply("record_decision", "dmo2-ok-nomethod", dict(depth_req_base, decision=oid("decision", "dmo2-ok-nomethod"), depth=d_nom["depth"], proposed_depth=d_nom["depth"],
                                                  request=dmo2_order, depth_intents=["rehearsal-v47"], depth_paths=["host/etc/agent-platform/policy.json"]))
lead_refused("record_decision", "dmo2-fwk", {"kind": "waive", "statement": "No.", "reason": "No.", "basis": "r", "session": "rehearsal-lead",
                                              "intent": intent_x, "decision": oid("decision", "dmo2-fwk"), "depth": "T2"}, "depth_fields_without_kind")
apply("record_decision", "dmo2-req-reuse", {"kind": "approval_with_reason", "statement": "Reuse request.", "reason": "Allowed.", "basis": "r", "session": "rehearsal-lead",
                                             "intent": intent_x, "decision": oid("decision", "dmo2-req-reuse"), "request": order_x})
as_role("design_lead", "record_decision", "dmo2-dl-depth", dict(depth_req_base, decision=oid("decision", "dmo2-dl-depth"), depth="T3", proposed_depth="T3",
                                                                 request=order_x, depth_intents=["rehearsal-v47"], depth_paths=["docs/x.md"], depth_method=True),
        "submission_criteria", "kind_not_for_design_lead")

# open_wave first_unit_form refusal (including embedded NUL bypass attempt).
bad_w = wave_p("rehearsal-bad-fu", 52, ["src/badfu/**"])
bad_w["first_units"] = ["bad/slash"]
lead_refused("open_wave", "dmo2-bad-fu", bad_w, "first_unit_form")
assert fn("sql_first_units_valid", {"list": ["a\x00bad!"]}, "lead") == 0
assert fn("sql_first_units_valid", {"list": ["ok-1.2_x"]}, "lead") == 1

# Non-array / mixed-type rejection is enforced by typed array<string> at the engine boundary; verify parity.
for bad_j in ("{}", '"rehearsal-v47"', ["rehearsal-v47", 1]):
    rc_b, out_b = ont_raw(["fn", "sql_design_depth_level"], body={"parameters": {"intent": intent_x, "intents": bad_j, "paths": ["docs/x.md"]}}, role_env="design_lead")
    assert rc_b != 0 and out_b.get("code") == "invalid_parameter", (bad_j, rc_b, out_b)
assert fn("sql_design_depth_level", {"intent": intent_x, "intents": ["rehearsal-v47"], "paths": ["docs/x.md"], "method": True}, "design_lead") == d_m["level"]

# depth_request_not_owners refusal (unverified request).
unver_req = created(apply("record_request", "dmo2-unver-rec", {"words": "Unverified.", "words_verified": False,
                                                                 "record": "rehearsal", "reading": "Unverified.", "kind": "order",
                                                                 "topic": "rehearsal-v47", "said_at": utc(NOW), "session": "rehearsal-lead", "runtime": "claude"}), "request")
apply("route_request", "dmo2-unver-rt", {"request": unver_req, "subject": intent_x})
lead_refused("record_decision", "dmo2-unver", dict(depth_req_base, decision=oid("decision", "dmo2-unver"), depth=d_nom["depth"], proposed_depth=d_nom["depth"],
                                                   request=unver_req, depth_intents=["rehearsal-v47"], depth_paths=["host/etc/agent-platform/policy.json"]),
             "depth_request_not_owners")

# sql_design_forest checks: header, head row, scoped =, embedded NUL / non-ASCII projected to ?, byte budget under Python default json.dumps.
forest_un = fn("sql_design_forest", {}, "design_lead")
assert forest_un[0]["row"] == "wave intent lead state mode line live stopped questions overlap wait wait_lead", forest_un[0]
assert forest_un[1]["row"].startswith("* * ~ - - - "), forest_un[1]
assert len(json.dumps(forest_un)) < 4000, len(json.dumps(forest_un))
forest_sc = fn("sql_design_forest", {"intent": "rehearsal-v47"}, "lead")
assert forest_sc[1]["row"].startswith("* rehearsal-v47 "), forest_sc[1]
assert len(json.dumps(forest_sc)) < 4000, len(json.dumps(forest_sc))

# wave_handover view renders cleanly for a selector and includes its selector text.
sel_p1 = fields_of(wave_p1)["selector"]
wh = ok(["render"], body={"view": "wave_handover", "args": {"selector": sel_p1}})
assert wh["status"] == "ok" and sel_p1 in json.dumps(wh), wh

# sql_design_amendments checks: newest first, clamped to <=10, statement_bytes preserved, includes unit membership.
for idx in range(11):
    apply("record_decision", f"dmo2-am-{idx}", {"decision": oid("decision", f"dmo2-am-{idx}"), "wave": wave_p1,
                                                "kind": "departure", "statement": f"Amend {idx} " + ("x" * 240),
                                                "reason": "Rehearsal.", "basis": "r", "session": "rehearsal-design"}, role="design_lead")
ams = fn("sql_design_amendments", {"intent": "rehearsal-v47"}, "design_lead")
assert len(ams) == 10 and ams[0]["statement_bytes"] > 200 and len(ams[0]["statement"]) == 200, (len(ams), ams[0])

# sql_design_ledger check: struct {asked, answered, open, decisions(JSON)} and since filter (open ignores since).
q_open = oid("question", "dmo2-q-open")
apply("ask_question", "dmo2-q-open", {"question": q_open, "wave": wave_p1, "from": "rehearsal-lead", "to": "design_lead",
                                      "class": "clarification", "text": "Open question?"}, role="lead")
led_all = fn("sql_design_ledger", {"intent": "rehearsal-v47"}, "design_lead")
assert isinstance(led_all, dict) and led_all["open"] >= 1 and isinstance(json.loads(led_all["decisions"]), list), led_all
led_fut = fn("sql_design_ledger", {"intent": "rehearsal-v47", "since": utc(NOW + 86400)}, "design_lead")
assert led_fut["asked"] == 0 and led_fut["answered"] == 0 and led_fut["open"] >= 1 and json.loads(led_fut["decisions"]) == [], led_fut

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
assert len(schema["grants"]) == 16, len(schema["grants"])
rule_grant = next(g for g in schema["grants"] if g.get("role") == "rule")
dispatch_grant = next(g for g in schema["grants"] if g.get("role") == "dispatch")
assert rule_grant["actions"] == [
    "ask_question",
    "block_wave",
    "end_suppression",
    "open_finding",
    "record_use",
    "reopen_finding",
    "see_finding_again",
    "set_suppression",
], rule_grant
assert rule_grant["functions"] == sorted(schema["functions"].keys()), rule_grant["functions"]
assert "sql_service_health" in rule_grant["functions"] and "sql_service_health" in dispatch_grant["functions"]
assert "approve_unit" not in rule_grant["actions"]
assert "record_service_pass" not in rule_grant["actions"]
for role_chk in ("dispatch", "rule"):
    rc, out = ont_raw(["fn", "sql_service_health"], body={"parameters": {}}, now=sp_now, role_env=role_chk)
    assert rc == 0 and out.get("function") == "sql_service_health", f"role={role_chk} rc={rc} out={out}"
if os.geteuid() == 0:
    as_role("rule", "approve_unit", "rule-ref-approve", {"unit": oid("unit", "missing"), "head": "a" * 40}, "not_granted")
    as_role("rule", "record_service_pass", "rule-ref-rsp", sp_body("ap-deliver.service", NOW, NOW + 1, NOW + 300, "ok", [sp_member("a", "ok")]), "not_granted")

print("v53 ont-sql rehearsal: ok")

# 30. work@54: G1 review lineage + additive telemetry hooks + sql_cost_by_role RFC3339 bounds.
g1_base = {"model": "fixture-model", "effort": "high", "prompt": "/tmp/g1.md", "prompt_sha256": "d" * 64, "round": 1}
for kind_unlinked in ("packet", "integrated", "integration", "design"):
    refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="subject_required",
            body={"action_type": "start_unit_review", "request_id": f"g1-unlinked-{kind_unlinked}", "agent": "rehearsal",
                  "session": "rehearsal-dispatch", "role": "dispatch",
                  "parameters": dict(g1_base, kind=kind_unlinked, head="a" * 40, author_family="anthropic")})

# Dependabot packet review without unit/intent is accepted.
g1_dep = created(apply("start_unit_review", "g1-dep-start",
                       dict(g1_base, kind="packet", head="b" * 40, repository="owner/repo", pull_request=540,
                            family="openai", author_family="dependabot"), role="dispatch"), "review")
apply("close_unit_review", "g1-dep-close", {"review": g1_dep, "verdict": "accept", "report": "/tmp/g1-dep.md",
                                            "report_sha256": "e" * 64}, role="dispatch")

# Intent-only packet review: accepted on start; close without session refused for accept, accepted for abandoned and with session.
g1_int_1 = created(apply("start_unit_review", "g1-int-1",
                         dict(g1_base, kind="packet", head="c" * 39 + "1", intent=intent_x), role="dispatch"), "review")
refused(["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="session_required",
        body={"action_type": "close_unit_review", "request_id": "g1-int-1-nosess", "agent": "rehearsal",
              "session": "rehearsal-dispatch", "role": "dispatch",
              "parameters": {"review": g1_int_1, "verdict": "accept", "report": "/tmp/g1-i1.md", "report_sha256": "e" * 64}})
apply("close_unit_review", "g1-int-1-ok", {"review": g1_int_1, "verdict": "accept", "report": "/tmp/g1-i1.md",
                                           "report_sha256": "e" * 64, "session": "g1-reviewer"}, role="dispatch")

g1_int_2 = created(apply("start_unit_review", "g1-int-2",
                         dict(g1_base, kind="packet", head="c" * 39 + "2", intent=intent_x), role="dispatch"), "review")
apply("close_unit_review", "g1-int-2-abn", {"review": g1_int_2, "verdict": "abandoned"}, role="dispatch")

# Unit-linked packet review: writer_cannot_review and session_required enforced on non-abandoned close; abandoned unobstructed.
g1_u = wave_unit("g1-unit", "plain", wave_n=8)
apply("record_head", "g1-unit-head", {"unit": g1_u, "head": "c" * 39 + "3", "writers": ["g1-writer"]}, role="dispatch")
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

# Additive telemetry hooks: start_run.trace_id, record_session.{effort,settled_usd_micros,trace_id}, extend_session.{effort,settled_usd_micros}.
t_run = created(apply("start_run", "g1-tel-start", {
    "role": "implementer", "runtime": "claude", "model": "fixture-model", "trace_id": "trace-start-1"
}, role="dispatch"), "run")
assert fields_of(t_run)["trace_id"] == "trace-start-1", fields_of(t_run)

t_now = utc(NOW - 60)
t_end = utc(NOW - 30)
t_end2 = utc(NOW - 10)
s_run = created(apply("record_session", "g1-tel-rec", {
    "session": "sess-tel-54", "role": "lead", "runtime": "claude", "model": "fixture-model",
    "started_at": t_now, "ended_at": t_end, "effort": "medium", "settled_usd_micros": 1250000, "trace_id": "trace-sess-1"
}, role="measure"), "run")
sf = fields_of(s_run)
assert sf["effort"] == "medium" and sf["settled_usd_micros"] == 1250000 and sf["trace_id"] == "trace-sess-1", sf
apply("extend_session", "g1-tel-ext", {
    "run": s_run, "ended_at": t_end2, "effort": "high", "settled_usd_micros": 2500000
}, role="measure")
sf2 = fields_of(s_run)
assert sf2["effort"] == "high" and sf2["settled_usd_micros"] == 2500000 and sf2["trace_id"] == "trace-sess-1", sf2

# sql_cost_by_role: YYYY-MM-DD and RFC3339 bounds return identical results.
t_day = t_now[:10]
c_day = fn("sql_cost_by_role", {"since": t_day, "until": t_day}, "lead")
c_rfc = fn("sql_cost_by_role", {"since": t_day + "T00:00:00Z", "until": t_day + "T23:59:59Z"}, "lead")
assert c_day == c_rfc and any(r["role"] == "lead" and r["usd"] == "2.500000" for r in c_day), (c_day, c_rfc)

print("v54 ont-sql rehearsal: ok")

# 31. work@55: Carbon+Opus-trimmed AP Orchestrator v2 additive fields, criteria & SQL functions.
assert "orchestration_plan" not in schema["object_types"]
r55 = created(apply("record_request", "w55-req", {
    "words": "Run Wave 3", "words_verified": True, "reading": "Wave 3 order",
    "kind": "order", "topic": "w55", "said_at": utc(NOW), "lane": "execution_order"
}), "request")
assert fields_of(r55)["lane"] == "execution_order", fields_of(r55)
# route_request omitting lane must preserve lane (or check behavior explicitly).
apply("route_request", "w55-route", {"request": r55, "subject": intent_x})
assert fields_of(r55)["lane"] == "execution_order", fields_of(r55)
apply("route_request", "w55-route-lane", {"request": r55, "subject": intent_x, "lane": "owner_approval"})
assert fields_of(r55)["lane"] == "owner_approval", fields_of(r55)

ar55_a = oid("automation_rule", "w55-rule-a")
ar55_b = oid("automation_rule", "w55-rule-b")
# Negative criteria checks for upsert_automation_rule (MF-03).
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
apply("upsert_automation_rule", "w55-ar-a-ok", {
    "automation_rule": ar55_a, "event_kind": "merge", "condition": "true",
    "effect_action": "deliver:run", "enabled": True, "cooldown_seconds": 60,
    "partition_key": "repo:lifecycle-platform/core", "mode": "active"
}, role="dispatch")
apply("upsert_automation_rule", "w55-ar-b-ok", {
    "automation_rule": ar55_b, "event_kind": "install", "condition": "true",
    "effect_action": "unit:used", "enabled": False, "cooldown_seconds": 30,
    "depends_on_rule": ar55_a, "paused_reason": "test_pause", "auto_paused_at": utc(NOW), "mode": "paused"
}, role="dispatch")
assert fields_of(ar55_b)["depends_on_rule"] == ar55_a and fields_of(ar55_b)["mode"] == "paused", fields_of(ar55_b)

# close_install duration_negative check (isolated store with installed_binaries pointing at ONT so CI needs no /usr/local/bin/ap).
INST_STORE = STORE.parent / "inst55_store"
INST_STORE.mkdir()
(INST_STORE / "roles.json").write_text((STORE / "roles.json").read_text(encoding="utf-8"), encoding="utf-8")
(INST_STORE / "roles.json").chmod(0o644)
inst_schema = json.loads(json.dumps(schema))
inst_schema["sources"]["installed_binaries"]["paths"] = [str(Path(ONT).resolve())]
INST_SCHEMA_FILE = STORE.parent / "inst55.schema.json"
INST_SCHEMA_FILE.write_text(json.dumps(inst_schema, indent=1, ensure_ascii=False) + "\n", encoding="utf-8")


def inst_call(args, body=None, now=None):
    cmd = [ONT, "--sql-store", str(INST_STORE)] + (["--now", str(now)] if now is not None else []) + args
    done = subprocess.run(cmd, input=json.dumps(body) if body is not None else None, text=True, capture_output=True)
    return done.returncode, json.loads(done.stdout)


assert inst_call(["schema", "install", str(INST_SCHEMA_FILE)])[0] == 0
assert inst_call(["index", "--source", "installed_binaries"])[0] == 0
art_key = str(Path(ONT).resolve())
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

# Wave partition_key / constraint_state + sql_orchestrator_queue row assertions (Opus F6).
apply("close_wave", "w55-free-d1", {"wave": oid("wave", "rehearsal-d1"), "reason": "Free domain slot for w55 queue test."})
w55 = oid("wave", "w55-q-wave")
apply("open_wave", "w55-wave-open", {
    "wave": w55, "intent": intent_x, "number": 55, "priority": 1,
    "design_path": "docs/designs/w55.md", "design_heading": "W55", "design_digest": "a" * 64,
    "limits": "2 units", "selector": "w55-q-wave", "mode": "standing", "line": "domain",
    "close_bar": "ok", "stop_condition": "stop", "baseline": "none: test",
    "write_paths": ["docs/w55/**"], "first_units": ["w55-u1"], "by": r55,
    "partition_key": "repo:lifecycle-platform/content", "constraint_state": "queued",
})
assert fields_of(w55)["partition_key"] == "repo:lifecycle-platform/content" and fields_of(w55)["constraint_state"] == "queued"

# sql_forest_brief & sql_orchestrator_queue under lead, rule, dispatch, and watch.
for r in ("lead", "rule", "dispatch", "watch"):
    fb = fn("sql_forest_brief", {}, r)
    assert len(fb) == 1 and fb[0]["rules_enabled"] >= 1 and fb[0]["rules_disabled"] >= 1, (r, fb)
    oq = fn("sql_orchestrator_queue", {}, r)
    row = next((x for x in oq if x["wave"] == "w55-q-wave"), None)
    assert row is not None and row["partition_key"] == "repo:lifecycle-platform/content" and row["constraint_state"] == "queued" and row["state"] == "planned", (r, oq)

print("v55 ont-sql rehearsal: ok")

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

# 3. set_suppression / end_suppression + sql_active_suppressions + refusal checks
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

def fn_at(name, params, role_env, ts):
    rc, out = ont_raw(["fn", name], body={"parameters": params}, now=ts, role_env=role_env)
    assert rc == 0 and out.get("function") == name, f"expected fn {name}: rc={rc} out={out}"
    return out["answer"]

act_sups = fn_at("sql_active_suppressions", {"scope": "pool", "target": "w56-pool-ok"}, "dispatch", NOW)
assert len(act_sups) == 1 and act_sups[0]["key"] == sup_id["native_key"] and act_sups[0]["finishing"] is True, act_sups
# Expired suppression returns empty with no action required.
assert fn_at("sql_active_suppressions", {"scope": "pool", "target": "w56-pool-ok"}, "dispatch", NOW + 7200) == []

p_sup = fn_at("sql_pace", {"pool": "w56-pool-ok", "priority": 1}, "dispatch", NOW)
assert len(p_sup) == 1 and p_sup[0]["start_allowed"] is False and p_sup[0]["reason"].startswith("suppressed:pool:"), p_sup

# End suppression + verify ended_by/ended_at + cannot re-end
expect_refused("end_suppression", "w56-end-rsn", {"suppression": sup_id, "end_reason": ""}, "suppression_end_reason_empty", role="lead")
expect_refused("end_suppression", "w56-end-role", {"suppression": sup_id, "end_reason": "no"}, "not_granted", role="watch")
apply("end_suppression", "w56-end-ok", {"suppression": sup_id, "end_reason": "quota recovered"}, role="lead")
assert fields_of(sup_id)["status"] == "ended" and fields_of(sup_id)["ended_by"] == "lead" and fields_of(sup_id)["ended_at"]
expect_refused("end_suppression", "w56-end-again", {"suppression": sup_id, "end_reason": "twice"}, "suppression_not_active", role="lead")

# Reserve floor breach check on sql_pace + sql_next_units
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

# Unit suppressed & reserve-blocked in sql_next_units (MF-A)
next_unit("n-w56-res", ["w56/r.rs"], intent=intent_x, runtime="rt-w56-res")
next_unit("n-w56-sup", ["w56/s.rs"], intent=intent_x, runtime="rt-w56")
sup_u = created(apply("set_suppression", "w56-sup-unit", {
    "scope": "unit", "target": "n-w56-sup", "starts_at": utc(NOW - 60),
    "until_at": utc(NOW + 3600), "reason": "unit brake", "finishing": True,
}, role="lead"), "suppression")
nu56 = {r["unit"]: r for r in fn_at("sql_next_units", {}, "dispatch", NOW) if r["repository"] == REPO_N}
assert (nu56["n-w56-res"]["decision"], nu56["n-w56-res"]["constraint"], nu56["n-w56-res"]["blocker"]) == ("wait", "pool_reserve", "w56-pool-reserve"), nu56["n-w56-res"]
assert (nu56["n-w56-sup"]["decision"], nu56["n-w56-sup"]["constraint"], nu56["n-w56-sup"]["blocker"]) == ("wait", "suppressed", sup_u["native_key"]), nu56["n-w56-sup"]
apply("end_suppression", "w56-sup-unit-end", {"suppression": sup_u, "end_reason": "done"}, role="lead")

# Soft threshold + priority 1: idle -> start_now, 1 running on same provider -> wait/pool_soft.
w56_soft_pool = oid("credit_pool", "w56-pool-soft-p1")
apply("upsert_credit_pool", "w56-cp-soft-p1", {
    "credit_pool": w56_soft_pool, "provider": "rt-w56-sp1", "pool_kind": "rolling_5h",
    "priority": 1, "remaining_pct": 25, "soft_used_pct": 70, "hard_used_pct": 95,
}, role="watch")
next_unit("n-w56-sp1-a", ["w56/sa.rs"], intent=intent_x, runtime="rt-w56-sp1", wave=55)
next_unit("n-w56-sp1-b", ["w56/sb.rs"], intent=intent_x, runtime="rt-w56-sp1", wave=55)
nu_idle = {r["unit"]: r for r in fn_at("sql_next_units", {}, "dispatch", NOW) if r["repository"] == REPO_N}
assert nu_idle["n-w56-sp1-a"]["priority"] == 1 and nu_idle["n-w56-sp1-a"]["decision"] == "start_now", nu_idle["n-w56-sp1-a"]
apply("start_unit", "n-w56-sp1-b-start", {"unit": oid("unit", "n-w56-sp1-b"), "intent": intent_x}, role="dispatch")
nu_busy = {r["unit"]: r for r in fn_at("sql_next_units", {}, "dispatch", NOW) if r["repository"] == REPO_N}
assert (nu_busy["n-w56-sp1-a"]["decision"], nu_busy["n-w56-sp1-a"]["constraint"], nu_busy["n-w56-sp1-a"]["blocker"]) == ("wait", "pool_soft", "w56-pool-soft-p1"), nu_busy["n-w56-sp1-a"]

# 4. offload_archive: import, record (monotonic + SF-A + SF-D), prune, close
a_imp = oid("offload_archive", "rebuildable-older-3d-20261219T000000Z-deadbeef")
a_imp_wt = "ap-archive:rebuildable:rebuildable-older-3d-20261219T000000Z-deadbeef"
expect_refused("import_offload_archive", "w56-imp-role", {
    "archive": a_imp, "archive_class": "rebuildable", "state": "planned", "word_target": a_imp_wt,
}, "not_granted", role="watch")
apply("import_offload_archive", "w56-imp-ok", {
    "archive": a_imp, "archive_class": "rebuildable", "state": "planned", "word_target": a_imp_wt,
    "dir_count": 2, "unresolved_hold_count": 0, "count": 2, "files": 10, "bytes": 1024,
}, role="lead")
assert fields_of(a_imp)["dir_count"] == 2 and fields_of(a_imp)["word_target"] == a_imp_wt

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

# sql_archives_pending_prune sees both a_imp (planned rebuildable) and a_live (restorable)
pend = {r["key"]: r for r in fn("sql_archives_pending_prune", {}, "watch")}
assert a_imp["native_key"] in pend and a_live["native_key"] in pend, pend
assert fn("sql_archives_pending_prune", {}, "rule") == fn("sql_archives_pending_prune", {}, "lead")

# Prune + close with owner_word bound strictly to $archive.word_target (SF-A)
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

# 32. work@57 (Wave 8): Top-3 hotspot rewrites + D1/D3/D5 + FX-1..FX-7 gates
print("rehearsing work@57 (FX-1..FX-7 + 56->57 upgrade + SQLite parity)...")

v57_mig_store = STORE.parent / "store-56-to-57"
v57_mig_store.mkdir(parents=True, exist_ok=True)
(v57_mig_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
SCHEMA_56 = STORE.parent / "work56.schema.json"
SCHEMA_56.write_text(schema_56_text, encoding="utf-8")

def ont_at(st, args, body=None, now=None, role_env="lead"):
    cmd = [ONT, "--sql-store", str(st)]
    if now is not None:
        cmd += ["--now", str(now)]
    cmd += args
    env = dict(os.environ, ONT_ROLE=role_env) if role_env else dict(os.environ)
    p = subprocess.run(cmd, input=(json.dumps(body) if body is not None else None), text=True, capture_output=True, env=env)
    return p.returncode, json.loads(p.stdout)

rc, out = ont_at(v57_mig_store, ["schema", "install", str(SCHEMA_56)])
assert rc == 0 and out["result"]["version"] == 56, out
rc, plan58 = ont_at(v57_mig_store, ["schema", "plan", str(SCHEMA)])
assert rc == 0 and plan58["breaking"] is False and plan58["uncovered"] == [], plan58
rc, inst58 = ont_at(v57_mig_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and inst58["result"]["version"] == 59, inst58

mig_ok = subprocess.run([str(SCHEMA.parent / "migrate"), str(v57_mig_store), "56", "57"], text=True, capture_output=True, env=dict(os.environ, ONT_BIN=ONT))
assert mig_ok.returncode == 0 and json.loads(mig_ok.stdout) == {"carried": 0, "already": 0, "without_role": 0}, (mig_ok.returncode, mig_ok.stdout, mig_ok.stderr)
mig_58 = subprocess.run([str(SCHEMA.parent / "migrate"), str(v57_mig_store), "57", "58"], text=True, capture_output=True, env=dict(os.environ, ONT_BIN=ONT))
assert mig_58.returncode == 0 and json.loads(mig_58.stdout) == {"carried": 0, "already": 0, "without_role": 0}, (mig_58.returncode, mig_58.stdout, mig_58.stderr)
mig_59 = subprocess.run([str(SCHEMA.parent / "migrate"), str(v57_mig_store), "58", "59"], text=True, capture_output=True, env=dict(os.environ, ONT_BIN=ONT))
assert mig_59.returncode == 0 and json.loads(mig_59.stdout) == {"carried": 0, "already": 0, "without_role": 0}, (mig_59.returncode, mig_59.stdout, mig_59.stderr)
mig_bad = subprocess.run([str(SCHEMA.parent / "migrate"), str(v57_mig_store), "59", "60"], text=True, capture_output=True, env=dict(os.environ, ONT_BIN=ONT))
assert mig_bad.returncode == 2 and json.loads(mig_bad.stdout) == {"status": "unknown_pair"}, (mig_bad.returncode, mig_bad.stdout)

# 32b. #1/#2/#3 SQLite parity: exact work@56 vs work@57 on a dedicated non-empty fixture covering ALL 10 wave exception kinds
def ins_head(db, ot, key, fields):
    wrapped = json.dumps({k: {"kind": "value", "value": v} for k, v in fields.items()})
    cur = db.execute(
        "INSERT INTO history(type, key, revision, source_revision, observed_at, fresh_until, change, coverage, fields, lineage, ingested_at, schema_version) "
        "VALUES (?, ?, 'r1', 'r1', ?, ?, 'initial', 'complete', ?, '{}', ?, 57)",
        (ot, key, NOW, NOW + 86400, wrapped, NOW),
    )
    db.execute(
        "INSERT OR REPLACE INTO heads(type, key, fields, revision, sequence, scope, retracted) VALUES (?, ?, ?, 'r1', ?, '{}', 0)",
        (ot, key, wrapped, cur.lastrowid),
    )

import sqlite3
par_store = STORE.parent / "store-w57-parity"
par_store.mkdir(parents=True, exist_ok=True)
(par_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
rc, out = ont_at(par_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out["result"]["version"] == 59, out
par_db = sqlite3.connect(str(par_store / "work.sqlite"))
par_db.create_function("ont_day", 1, lambda ts: datetime.datetime.fromtimestamp(int(ts), datetime.timezone.utc).strftime("%Y-%m-%d"))
par_ref = lambda t, k: {"object_type": t, "namespace": NS, "native_key": k}
ins_head(par_db, "intent", "pi1", {"status": "confirmed", "outcome": "o1", "amended_at": utc(NOW - 500)})
ins_head(par_db, "intent", "pi2", {"status": "draft", "outcome": "o2", "amended_at": utc(NOW - 400)})
ins_head(par_db, "hold", "ph1", {"status": "active"})
ins_head(par_db, "credit_pool", "pcp1", {"pool_kind": "monthly_credit", "remaining_pct": 50, "priority": 1, "expires_at": "2027-01-01T00:00:00Z"})
ins_head(par_db, "wave", "pw1", {"number": 1, "state": "running", "intent": par_ref("intent", "pi1")})
ins_head(par_db, "unit", "pu-ov1", {"lane": "objective", "state": "running", "intent": par_ref("intent", "pi1"), "wave_ref": par_ref("wave", "pw1"), "repository": "o/r", "write_set": ["src/a/**", "src/exact.rs"]})
ins_head(par_db, "unit", "pu-ov2", {"lane": "objective", "state": "ready", "intent": par_ref("intent", "pi2"), "repository": "o/r", "write_set": ["src/a/b.rs", "src/exact.rs"]})
ins_head(par_db, "unit", "pu-owing", {"lane": "objective", "state": "merged", "intent": par_ref("intent", "pi1"), "use": "real use"})
ins_head(par_db, "unit", "pu-stop", {"state": "stopped", "stop_cause": "boom", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "unit", "pu-rdy", {"state": "ready", "ready_at": utc(NOW - 3600), "waits_on": "start failed", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "unit", "pu-app", {"state": "accepted", "guarded": 1, "head": "h1", "approved_head": "", "approval_packet_digest": "dig1", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "unit", "pu-pkt", {"state": "accepted", "guarded": 1, "head": "h2", "approved_head": "", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "unit", "pu-amd", {"state": "draft", "stop_cause": "prev stop", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "unit", "pu-eff", {"state": "accepted", "class": "effect", "guarded": 0, "head": "h3", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "unit", "pu-mref", {"state": "accepted", "guarded": 0, "class": "plain", "head": "h4", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "merge", "pm-ref", {"unit": par_ref("unit", "pu-mref"), "head": "h4", "status": "closed", "outcome": "check_failed", "queued_at": utc(NOW - 100)})
ins_head(par_db, "unit", "pu-done", {"state": "done", "wave_ref": par_ref("wave", "pw1")})
ins_head(par_db, "install", "pins-f", {"outcome": "failed"})
ins_head(par_db, "merge", "pm-ins", {"unit": par_ref("unit", "pu-done"), "install": par_ref("install", "pins-f"), "installed_at": utc(NOW - 50), "status": "closed", "outcome": "landed", "queued_at": utc(NOW - 60)})
ins_head(par_db, "finding", "pf-unit", {"state": "open", "unit": par_ref("unit", "pu-done"), "severity": "urgent", "summary": "s1"})
ins_head(par_db, "finding", "pf-subj", {"state": "open", "subject": par_ref("unit", "pu-done"), "severity": "act", "summary": "s2"})
ins_head(par_db, "question", "pq-due", {"state": "open", "wave": par_ref("wave", "pw1"), "due_at": utc(NOW - 10), "text": "q"})
ins_head(par_db, "question", "pq-eq", {"state": "open", "wave": par_ref("wave", "pw1"), "due_at": utc(NOW), "text": "q-boundary"})
par_db.commit()

for fn_name, params in [
    ("sql_work_brief", {}),
    ("sql_write_set_overlap", {}),
    ("sql_wave_exceptions", {"wave": "pw1", "now": NOW}),
]:
    cur56 = par_db.execute(schema_56["functions"][fn_name]["sql"], params)
    c56, r56 = [d[0] for d in cur56.description], [list(r) for r in cur56.fetchall()]
    cur57 = par_db.execute(schema["functions"][fn_name]["sql"], params)
    c57, r57 = [d[0] for d in cur57.description], [list(r) for r in cur57.fetchall()]
    assert len(r56) > 0, (fn_name, "parity fixture must be non-empty")
    assert c56 == c57 and r56 == r57, (fn_name, c56, c57, len(r56), len(r57), r56[:3], r57[:3])
    if fn_name == "sql_wave_exceptions":
        want_kinds = {"stopped", "ready_waiting", "approve", "packet_missing", "amended_after_stop", "effect_unguarded", "merge_refused", "install_failed", "finding_open", "question_due"}
        assert {r[0] for r in r57} == want_kinds, {r[0] for r in r57}
        assert not any(r[1] == "pq-eq" for r in r57), "question_due strict < boundary failed"
    print(f"SQLite parity {fn_name}: {len(r56)}={len(r57)} rows, 0 diffs")
par_db.close()

# 32c. FX-5: D1 sql_ontology_governance_metrics empty window + literal §4.1 5-merge fixture (4/2/2/1/5000)
d1_store = STORE.parent / "store-w57-d1"
d1_store.mkdir(parents=True, exist_ok=True)
(d1_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
rc, out = ont_at(d1_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out["result"]["version"] == 59, out

def d1_fn(name, params, now=NOW, role="lead"):
    rc, out = ont_at(d1_store, ["fn", name], {"parameters": params}, now=now, role_env=role)
    assert rc == 0 and out.get("function") == name, (name, out)
    return out

empty_d1 = d1_fn("sql_ontology_governance_metrics", {"since": "2026-12-01T00:00:00Z", "until": "2026-12-10T00:00:00Z"})["answer"]
assert len(empty_d1) == 6
for row in empty_d1:
    assert all(v is not None for v in row.values()), row
    assert (row["denominator"], row["governed_ok"], row["unresolved_count"], row["exempt_count"], row["rate_bps"]) == (0, 0, 0, 0, -1), row

d1_since_ts = int(datetime.datetime(2026, 12, 1, 0, 0, tzinfo=datetime.timezone.utc).timestamp())
d1_mid_ts = d1_since_ts + 3600
d1_until_ts = int(datetime.datetime(2026, 12, 10, 0, 0, tzinfo=datetime.timezone.utc).timestamp())
d1_after_ts = d1_until_ts + 3600
d1_db = sqlite3.connect(str(d1_store / "work.sqlite"))
def ins_head(db, ot, key, fields):
    wrapped = json.dumps({k: {"kind": "value", "value": v} for k, v in fields.items()})
    cur = db.execute(
        "INSERT INTO history(type, key, revision, source_revision, observed_at, fresh_until, change, coverage, fields, lineage, ingested_at, schema_version) "
        "VALUES (?, ?, 'r1', 'r1', ?, ?, 'initial', 'complete', ?, '{}', ?, 57)",
        (ot, key, NOW, NOW + 86400, wrapped, NOW),
    )
    db.execute(
        "INSERT OR REPLACE INTO heads(type, key, fields, revision, sequence, scope, retracted) VALUES (?, ?, ?, 'r1', ?, '{}', 0)",
        (ot, key, wrapped, cur.lastrowid),
    )
ins_head(d1_db, "decision", "dec-1", {"at": utc(d1_mid_ts), "subject": "s", "decided_by": "user", "status": "current"})
ins_head(d1_db, "unit", "u-ok", {"lane": "objective", "state": "merged", "use": "real use", "merged_at": utc(d1_mid_ts), "used_at": utc(d1_mid_ts + 60)})
ins_head(d1_db, "unit", "u-ex", {"lane": "objective", "state": "merged", "use": "none:internal", "merged_at": utc(d1_mid_ts)})
ins_head(d1_db, "install", "ins-ok", {"started_at": utc(d1_mid_ts), "closed_at": utc(d1_mid_ts + 60), "outcome": "installed"})
ins_head(d1_db, "install", "ins-ns", {"started_at": utc(d1_mid_ts), "outcome": "not_started"})
# Exact FX-5 5-merge fixture: 2 landed before until, 1 landed after until, 1 conflict, 1 withdrawn -> 4/2/2/1/5000
ins_head(d1_db, "merge", "m-l1", {"queued_at": utc(d1_mid_ts), "closed_at": utc(d1_mid_ts + 60), "outcome": "landed", "status": "closed"})
ins_head(d1_db, "merge", "m-l2", {"queued_at": utc(d1_mid_ts + 10), "closed_at": utc(d1_mid_ts + 70), "outcome": "landed", "status": "closed"})
ins_head(d1_db, "merge", "m-l3-late", {"queued_at": utc(d1_mid_ts + 20), "closed_at": utc(d1_after_ts), "outcome": "landed", "status": "closed"})
ins_head(d1_db, "merge", "m-conflict", {"queued_at": utc(d1_mid_ts + 30), "closed_at": utc(d1_mid_ts + 90), "outcome": "conflict", "status": "closed"})
ins_head(d1_db, "merge", "m-withdrawn", {"queued_at": utc(d1_mid_ts + 40), "closed_at": utc(d1_mid_ts + 100), "outcome": "withdrawn", "status": "closed"})
ins_head(d1_db, "finding", "f-cl", {"state": "closed", "severity": "act", "first_seen_at": utc(d1_mid_ts), "ended_at": utc(d1_mid_ts + 60), "summary": "ok"})
ins_head(d1_db, "finding", "f-pl", {"state": "planned", "severity": "info", "first_seen_at": utc(d1_mid_ts), "summary": "still planned"})
ins_head(d1_db, "question", "q-ans", {"state": "answered", "asked_at": utc(d1_mid_ts), "answered_at": utc(d1_mid_ts + 60), "text": "q"})
d1_db.commit()
d1_db.close()

pop_d1 = {r["metric"]: r for r in d1_fn("sql_ontology_governance_metrics", {"since": utc(d1_since_ts), "until": utc(d1_until_ts)}, now=d1_until_ts)["answer"]}
assert (pop_d1["merge_landed"]["denominator"], pop_d1["merge_landed"]["governed_ok"], pop_d1["merge_landed"]["unresolved_count"], pop_d1["merge_landed"]["exempt_count"], pop_d1["merge_landed"]["rate_bps"]) == (4, 2, 2, 1, 5000), pop_d1["merge_landed"]
assert (pop_d1["decisions_recorded"]["denominator"], pop_d1["decisions_recorded"]["rate_bps"]) == (1, 10000), pop_d1["decisions_recorded"]
assert (pop_d1["unit_use_verified"]["denominator"], pop_d1["unit_use_verified"]["governed_ok"], pop_d1["unit_use_verified"]["exempt_count"]) == (1, 1, 1), pop_d1["unit_use_verified"]
assert (pop_d1["install_succeeded"]["denominator"], pop_d1["install_succeeded"]["governed_ok"], pop_d1["install_succeeded"]["exempt_count"]) == (1, 1, 1), pop_d1["install_succeeded"]
assert (pop_d1["finding_resolved"]["denominator"], pop_d1["finding_resolved"]["governed_ok"], pop_d1["finding_resolved"]["unresolved_count"]) == (2, 1, 1), pop_d1["finding_resolved"]
assert (pop_d1["question_answered"]["denominator"], pop_d1["question_answered"]["governed_ok"]) == (1, 1), pop_d1["question_answered"]

# 32d. FX-6: D3 ready_unit objective_use_required direct ont refusals & acceptances
d3_intent = intent_x
for idx, bad in enumerate([None, "", "none:", "none: "]):
    u_bad = oid("unit", f"d3-bad-{idx}")
    p = {"unit": u_bad, "lane": "objective", "class": "plain", "intent": d3_intent, "objective": "bad",
         "repository": "owner/repo", "write_set": [f"src/d3b{idx}/**"], "acceptance": [{"check": "./c", "kind": "invariant"}],
         "implementer": tier, "verifier": tier}
    if bad is not None:
        p["use"] = bad
    apply("add_unit", f"d3-bad-add-{idx}", p)
    expect_refused("ready_unit", f"d3-bad-rdy-{idx}", {"unit": u_bad, "intent": d3_intent}, "objective_use_required")
for idx, good in enumerate(["real run proof", "none:internal schema refactor"]):
    u_ok = oid("unit", f"d3-ok-{idx}")
    apply("add_unit", f"d3-ok-add-{idx}", {
        "unit": u_ok, "lane": "objective", "class": "plain", "intent": d3_intent, "objective": "ok",
        "use": good, "repository": "owner/repo", "write_set": [f"src/d3o{idx}/**"],
        "acceptance": [{"check": "./c", "kind": "invariant"}], "implementer": tier, "verifier": tier,
    })
    apply("ready_unit", f"d3-ok-rdy-{idx}", {"unit": u_ok, "intent": d3_intent})
u_small = oid("unit", "d3-small")
apply("add_unit", "d3-small-add", {
    "unit": u_small, "lane": "small", "class": "plain", "origin": req_id, "objective": "small without use",
    "repository": "owner/repo", "write_set": ["src/d3small/**"],
    "acceptance": [{"check": "./c", "kind": "invariant"}], "implementer": tier, "verifier": tier,
})
apply("ready_unit", "d3-small-rdy", {"unit": u_small})

# 32e. FX-3 + FX-4 + FX-7: D5 sql_decisions_due (205 Korean drain, fail-closed no-kind, escaping byte cap, future suppression)
d5_store = STORE.parent / "store-w57-d5"
d5_store.mkdir(parents=True, exist_ok=True)
(d5_store / "roles.json").write_bytes((STORE / "roles.json").read_bytes())
rc, out = ont_at(d5_store, ["schema", "install", str(SCHEMA)])
assert rc == 0 and out["result"]["version"] == 59, out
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
assert rc == 0 and out["result"]["version"] == 59, out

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

# watch MUST be denied stamp_offload_verified_at, record_restore_attestation, auto_prune_offload_archive
w59_must_refuse("stamp_offload_verified_at", "w59-st-watch", {"archive": A_NEW}, role="watch", now=T_PROM, want_code="not_granted")
w59_must_refuse("record_key_canary", "w59-can-watch", {
    "attestation": oid("restore_attestation", "att-can-1"),
    "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1, "manifest_sha256": SHA_M1,
    "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1, "verifier_host": "pc",
    "verifier_key_id": "k1", "nonce_sha256": NONCE_1, "signature": "sig", "verified_at": utc(T_PROM),
}, role="watch", now=T_PROM, want_code="not_granted")
w59_must_refuse("auto_prune_offload_archive", "w59-ap-watch", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="watch", now=T_PROM, want_code="not_granted")

# stamp_offload_verified_at by prune_runner succeeds once, refuses second time
w59_must_ok("stamp_offload_verified_at", "w59-st-leg", {"archive": A_LEGACY}, role="prune_runner", now=T_PROM)
w59_must_ok("stamp_offload_verified_at", "w59-st-new", {"archive": A_NEW}, role="prune_runner", now=T_PROM)
w59_must_refuse("stamp_offload_verified_at", "w59-st-dup", {"archive": A_NEW}, role="prune_runner", now=T_PROM, want_failed="stamp_verified_precondition")

# Legacy archive MUST be refused under V1
T_PRUNE = T_PROM + 8 * 86400
w59_must_ok("record_key_canary", "w59-can-ok", {
    "attestation": oid("restore_attestation", "att-can-1"),
    "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1, "manifest_sha256": SHA_M1,
    "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1, "verifier_host": "pc",
    "verifier_key_id": "k1", "nonce_sha256": NONCE_1, "signature": "sig", "verified_at": utc(T_PRUNE),
}, role="attest_verifier", now=T_PRUNE)

# MF-2: key_canary ALONE must NOT satisfy pipeline proof!
w59_must_refuse("auto_prune_offload_archive", "w59-ap-nocanary-pipe", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")
# MF-1: legacy archive refused under V1
w59_must_refuse("auto_prune_offload_archive", "w59-ap-legacy-v1", {
    "archive": A_LEGACY, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

# MF-1: attest_verifier records archive_v2 for A_LEGACY (legacy_source=True -> cannot launder into V1 proof!)
w59_must_refuse("record_restore_attestation", "w59-att-leg-launder", {
    "attestation": oid("restore_attestation", "att-v2-leg-bad"),
    "attestation_id": "att-v2-leg-bad",
    "legacy_source": False,
    "archive": A_LEGACY, "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1,
    "manifest_sha256": SHA_M1, "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1,
    "verifier_host": "pc", "verifier_key_id": "k1", "nonce_sha256": NONCE_1,
    "signature": "sig-v2", "verified_at": utc(T_PRUNE),
}, role="attest_verifier", now=T_PRUNE, want_failed="attestation_legacy_flag_invalid")
w59_must_ok("record_restore_attestation", "w59-att-leg", {
    "attestation": oid("restore_attestation", "att-v2-leg"),
    "attestation_id": "att-v2-leg",
    "legacy_source": True,
    "archive": A_LEGACY, "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1,
    "manifest_sha256": SHA_M1, "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1,
    "verifier_host": "pc", "verifier_key_id": "k1", "nonce_sha256": NONCE_1,
    "signature": "sig-v2", "verified_at": utc(T_PRUNE),
}, role="attest_verifier", now=T_PRUNE)

# Still refused for A_NEW until a NON-LEGACY archive_v2 proves pipeline_digest!
w59_must_refuse("auto_prune_offload_archive", "w59-ap-only-legacy-pipe", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

# Record non-legacy archive_v2 for A_NEW (legacy_source=False) -> now V1 pipeline proof holds!
w59_must_ok("record_restore_attestation", "w59-att-new", {
    "attestation": oid("restore_attestation", "att-v2-new"),
    "attestation_id": "att-v2-new",
    "legacy_source": False,
    "archive": A_NEW, "archive_class": "evals-gt7d", "pipeline_digest": PIPE_1,
    "manifest_sha256": SHA_M1, "ciphertext_sha256": SHA_CT1, "recipient_keyid": KID_1,
    "verifier_host": "pc", "verifier_key_id": "k1", "nonce_sha256": NONCE_1,
    "signature": "sig-v2-new", "verified_at": utc(T_PRUNE),
}, role="attest_verifier", now=T_PRUNE)

# Before grace (T_PROM + 6d) still refused
w59_must_refuse("auto_prune_offload_archive", "w59-ap-early", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PROM + 6 * 86400, want_failed="auto_prune_gate_refused")

# Now A_NEW has split V1 proof (archive_v2 on same class+pipeline_digest AND fresh key liveness) + grace >= 7d -> SUCCEEDS!
w59_must_ok("auto_prune_offload_archive", "w59-ap-ok", {
    "archive": A_NEW, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE)
w59_must_ok("close_offload_archive", "w59-cl-ok", {
    "archive": A_NEW, "prune_policy_id": POLICY_V1_ID,
}, role="prune_runner", now=T_PRUNE)

# Revoke immediately blocks subsequent auto-prune
w59_must_ok("revoke_standing_prune_policy", "w59-rev-ok", {
    "policy": POLICY_V1, "revoke_reason": "drill revoke",
}, role="prune_runner", now=T_PRUNE)
w59_must_refuse("auto_prune_offload_archive", "w59-ap-revoked", {
    "archive": A_LEGACY, "policy": POLICY_V1, "policy_key": POLICY_V1_ID, "deleted": 1, "bytes_freed": 512,
}, role="prune_runner", now=T_PRUNE, want_failed="auto_prune_gate_refused")

print("v59 Wave 19B rehearsal: ok")
print("v57 ont-sql rehearsal: ok")

PY
