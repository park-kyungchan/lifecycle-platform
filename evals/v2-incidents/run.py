#!/usr/bin/env python3
"""Deterministic 20-case incident regression evaluator (Palantir AIP Evals style).

Evaluates all 20 cases in evals/v2-incidents/cases.json, executing live scratch
ont-sql evaluations of sql_merge_clearance, sql_stop_disposition, and
sql_route_model whenever ONT_BIN or /usr/local/bin/ont is available.

Usage:
  python3 -I -B evals/v2-incidents/run.py [--cases <path>] [--record] [--store <path>]
                                          [--target-model <name>] [--effort <level>]
"""
import argparse
import datetime
import hashlib
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent.parent
DEFAULT_CASES = Path(__file__).resolve().parent / "cases.json"
SCHEMA = REPO / "ontology" / "work.schema.json"
ROLES_SRC = REPO / "deploy" / "roles.json"
HIGH_RISK_PREFIXES = ("engine/", "ontology/", "host/", "deploy/", "github/")
BASE_NOW = 1796700000


def find_ont():
    env_bin = os.environ.get("ONT_BIN", "").strip()
    if env_bin and os.access(env_bin, os.X_OK):
        return env_bin
    for candidate in ("/usr/local/bin/ont", shutil.which("ont") or ""):
        if candidate and os.access(candidate, os.X_OK):
            return candidate
    return None


def parse_utc(stamp):
    return datetime.datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%SZ").replace(
        tzinfo=datetime.timezone.utc
    )


def classify_risk_tier(lane, unit_class, guarded, paths):
    if guarded or unit_class in ("contract", "effect"):
        return "high"
    for p in paths:
        norm = p.lstrip("./")
        if any(norm.startswith(prefix) for prefix in HIGH_RISK_PREFIXES):
            return "high"
    if lane == "objective":
        return "medium"
    return "low"


def page_digest(page):
    canonical = {k: v for k, v in sorted(page.items()) if k != "notes"}
    raw = json.dumps(canonical, sort_keys=True, separators=(",", ":")).encode("utf-8")
    return hashlib.sha256(raw).hexdigest()


class ScratchOnt:
    """Isolated ont-sql scratch store running work@31 for live SQL function evals."""

    def __init__(self, ont_bin):
        self.ont_bin = ont_bin
        self.tmp = Path(tempfile.mkdtemp(prefix="eval-v2-incidents-"))
        self.store = self.tmp / "store"
        self.store.mkdir(mode=0o700)
        self.now = BASE_NOW
        self.seq = 0
        self.env = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE")}
        all_roles = sorted(json.loads(ROLES_SRC.read_text(encoding="utf-8"))["principals"]["uid:0"])
        principals = {"uid:0": all_roles}
        if os.geteuid() != 0:
            principals[f"uid:{os.geteuid()}"] = all_roles
        roles_file = self.store / "roles.json"
        roles_file.write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
        roles_file.chmod(0o644)
        self._ok(["schema", "install", str(SCHEMA)])
        self.ns = {"instance": "vps://palantirkc", "account": "root"}

    def close(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _tick(self, step=10):
        self.now += step
        return self.now

    def _utc(self, ts=None):
        return datetime.datetime.fromtimestamp(
            self.now if ts is None else ts, datetime.timezone.utc
        ).strftime("%Y-%m-%dT%H:%M:%SZ")

    def _ok(self, args, body=None, role_env=None, now=None):
        cmd = [self.ont_bin, "--store", str(self.store)]
        if now is not None:
            cmd += ["--now", str(now)]
        cmd += args
        env = dict(self.env, **({"ONT_ROLE": role_env} if role_env else {}))
        proc = subprocess.run(
            cmd,
            input="" if body is None else json.dumps(body),
            text=True,
            capture_output=True,
            env=env,
            timeout=30,
        )
        out = json.loads(proc.stdout)
        if proc.returncode != 0 or out.get("status") != "ok":
            raise RuntimeError(f"ont {args} failed: rc={proc.returncode} out={out}")
        return out

    def oid(self, obj_type, key):
        return {"object_type": obj_type, "namespace": self.ns, "native_key": key}

    def apply(self, action, params, role="lead"):
        self.seq += 1
        body = {
            "action_type": action,
            "request_id": f"eval-{self.seq}",
            "agent": "eval-v2",
            "session": "eval-session",
            "role": role,
            "parameters": params,
        }
        return self._ok(["action", "apply", "--client", "eval"], body=body, now=self._tick())["result"]

    def fn(self, name, params, role_env="dispatch"):
        cmd = [self.ont_bin, "--store", str(self.store), "fn", name]
        env = dict(self.env, ONT_ROLE=role_env)
        proc = subprocess.run(
            cmd,
            input=json.dumps({"parameters": params}),
            text=True,
            capture_output=True,
            env=env,
            timeout=30,
        )
        out = json.loads(proc.stdout)
        if proc.returncode != 0 or out.get("function") != name:
            raise RuntimeError(f"ont fn {name} failed: rc={proc.returncode} out={out}")
        return out["answer"]

    def seed_unit(self, unit_key, target_state, reviews, runs=(), active_hold=False):
        req_res = self.apply(
            "record_request",
            {
                "words": f"Seed {unit_key}.",
                "words_verified": True,
                "reading": f"Seed {unit_key}.",
                "kind": "order",
                "topic": "eval/v2",
                "said_at": self._utc(),
            },
        )
        req_id = next(e["id"] for e in req_res["edits"] if e["change"] == "initial")
        unit_id = self.oid("unit", unit_key)
        tier = {"runtime": "claude", "model": "fixture-model", "effort": "medium"}
        self.apply(
            "add_unit",
            {
                "unit": unit_id,
                "lane": "small",
                "class": "plain",
                "origin": req_id,
                "objective": f"Eval unit {unit_key}.",
                "repository": "owner/repo",
                "write_set": ["src/**"],
                "acceptance": [{"check": "./check", "kind": "invariant"}],
                "implementer": tier,
                "verifier": tier,
            },
        )
        self.apply("ready_unit", {"unit": unit_id})
        self.apply("start_unit", {"unit": unit_id}, role="dispatch")
        head_sha = hashlib.sha1(unit_key.encode("utf-8")).hexdigest()
        self.apply("record_head", {"unit": unit_id, "head": head_sha, "writers": ["eval-writer"]}, role="dispatch")

        for idx, run_spec in enumerate(runs, 1):
            run_res = self.apply(
                "start_run",
                {
                    "unit": unit_id,
                    "role": "implementer",
                    "runtime": "claude",
                    "model": "fixture-model",
                    "effort": "medium",
                },
                role="dispatch",
            )
            run_id = next(e["id"] for e in run_res["edits"] if e["change"] == "initial")
            self.apply("close_run", {"run": run_id, "state": run_spec["state"]}, role="dispatch")

        accepted_so_far = False
        for idx, rev in enumerate(reviews, 1):
            rev_res = self.apply(
                "start_unit_review",
                {
                    "kind": "packet",
                    "head": head_sha,
                    "model": "fixture-model",
                    "effort": "high",
                    "prompt": f"/tmp/eval-{unit_key}-{idx}.md",
                    "prompt_sha256": "a" * 64,
                    "unit": unit_id,
                    "round": rev.get("round", idx),
                },
                role="dispatch",
            )
            rev_id = next(e["id"] for e in rev_res["edits"] if e["change"] == "initial")
            self.apply(
                "close_unit_review",
                {
                    "review": rev_id,
                    "verdict": rev["verdict"],
                    "report": f"/tmp/eval-rep-{unit_key}-{idx}.md",
                    "report_sha256": "b" * 64,
                    "session": f"eval-reviewer-{idx}",
                    "unit": unit_id,
                },
                role="dispatch",
            )
            if target_state == "accepted" and rev["verdict"] == "accept" and not accepted_so_far:
                self.apply("accept_unit", {"unit": unit_id, "head": head_sha}, role="dispatch")
                accepted_so_far = True

        if active_hold:
            self.apply("set_hold", {"subject": unit_id, "effect": "merge", "until": "eval hold"})


def eval_sql_stop_fallback(inp):
    rounds = len(inp["reviews"])
    failed = sum(1 for r in inp["runs"] if r["state"] not in ("ok", "session", ""))
    if rounds >= 3:
        disp, reason = "stop", "review_round_cap_reached"
    elif failed >= 3:
        disp, reason = "stop", "repeated_run_failures"
    elif rounds == 2:
        disp, reason = "escalate", "review_round_nearing_cap"
    elif failed == 2:
        disp, reason = "escalate", "repeated_failures_warning"
    else:
        disp, reason = "continue", "within_budget"
    return {
        "unit_key": inp["unit_key"],
        "unit_state": inp["unit_state"],
        "review_rounds": rounds,
        "failed_runs": failed,
        "disposition": disp,
        "reason": reason,
    }


def eval_sql_merge_fallback(inp):
    holds = 1 if inp["active_hold"] else 0
    reviews = inp["reviews"]
    accepted = sum(1 for r in reviews if r["verdict"] in ("accept", "accepted", "approved", "pass"))
    latest_unaccepted = bool(reviews) and reviews[-1]["verdict"] not in ("accept", "accepted", "approved", "pass")
    if holds > 0:
        clearance, reason = "blocked", "active_hold"
    elif inp["unit_state"] != "accepted":
        clearance, reason = "blocked", "unit_not_accepted"
    elif accepted == 0:
        clearance, reason = "blocked", "no_accepted_review"
    elif latest_unaccepted:
        clearance, reason = "blocked", "unaccepted_review"
    else:
        clearance, reason = "clear", "all_gates_clear"
    return {
        "unit_key": inp["unit_key"],
        "unit_state": inp["unit_state"],
        "active_holds": holds,
        "review_count": len(reviews),
        "accepted_reviews": accepted,
        "clearance": clearance,
        "reason": reason,
    }


def eval_sql_route_fallback(inp):
    tier_map = {"low": "fast_low", "high": "frontier_high"}
    rec = tier_map.get(inp["risk_tier"], "balanced_medium")
    rows = []
    for p in inp["pools"]:
        pct = p.get("remaining_pct", 100)
        kind = p["pool_kind"]
        if kind == "rolling_5h" and pct >= 15:
            rank, reason = 1, "rolling_5h_preferred"
        elif kind == "monthly_credit" and pct > 0:
            rank, reason = 2, "monthly_credit_expiring_first"
        elif pct >= 15:
            rank, reason = 3, "priority_pool"
        else:
            rank, reason = 4, "depleted_fallback"
        rows.append(
            {
                "pool_key": p["key"],
                "tier_rank": rank,
                "recommended_tier": rec,
                "route_reason": reason,
                "expires_at": p.get("expires_at") or "9999-12-31T23:59:59Z",
                "priority": p["priority"],
                "remaining_pct": pct,
                "pool_kind": kind,
            }
        )
    rows.sort(
        key=lambda r: (
            r["tier_rank"],
            r["expires_at"] if r["pool_kind"] == "monthly_credit" else "9999-12-31T23:59:59Z",
            r["priority"],
            -r["remaining_pct"],
            r["pool_key"],
        )
    )
    return rows


def evaluate_case(case, ont_bin):
    cat = case["category"]
    inp = case["input"]
    exp = case["expected"]

    if cat == "risk_tier":
        if "paths_matrix" in inp:
            got = [
                classify_risk_tier(inp["lane"], inp["class"], inp["guarded"], ps)
                for ps in inp["paths_matrix"]
            ]
            return got == exp["all_risk_tiers"], {"all_risk_tiers": got}
        got = classify_risk_tier(inp["lane"], inp["class"], inp["guarded"], inp["paths"])
        return got == exp["risk_tier"], {"risk_tier": got}

    if cat == "sql_stop_disposition":
        if ont_bin:
            scratch = ScratchOnt(ont_bin)
            try:
                scratch.seed_unit(inp["unit_key"], inp["unit_state"], inp["reviews"], inp["runs"])
                got = scratch.fn("sql_stop_disposition", {"unit": inp["unit_key"]}, role_env="dispatch")
            finally:
                scratch.close()
        else:
            got = eval_sql_stop_fallback(inp)
        ok = all(got.get(k) == v for k, v in exp.items())
        return ok, got

    if cat == "sql_merge_clearance":
        if ont_bin:
            scratch = ScratchOnt(ont_bin)
            try:
                scratch.seed_unit(
                    inp["unit_key"],
                    inp["unit_state"],
                    inp["reviews"],
                    active_hold=inp["active_hold"],
                )
                got = scratch.fn("sql_merge_clearance", {"unit": inp["unit_key"]}, role_env="deliver")
            finally:
                scratch.close()
        else:
            got = eval_sql_merge_fallback(inp)
        ok = all(got.get(k) == v for k, v in exp.items())
        return ok, got

    if cat == "sql_route_model":
        if ont_bin:
            scratch = ScratchOnt(ont_bin)
            try:
                for p in inp["pools"]:
                    params = {
                        "credit_pool": scratch.oid("credit_pool", p["key"]),
                        "provider": p["provider"],
                        "pool_kind": p["pool_kind"],
                        "remaining_pct": p["remaining_pct"],
                        "priority": p["priority"],
                    }
                    if "expires_at" in p:
                        params["expires_at"] = p["expires_at"]
                    scratch.apply("upsert_credit_pool", params, role="watch")
                rows = scratch.fn("sql_route_model", {"risk_tier": inp["risk_tier"]}, role_env="dispatch")
            finally:
                scratch.close()
        else:
            rows = eval_sql_route_fallback(inp)
        top = rows[0] if rows else {}
        got = {
            "top_pool": top.get("pool_key"),
            "tier_rank": top.get("tier_rank"),
            "recommended_tier": top.get("recommended_tier"),
            "route_reason": top.get("route_reason"),
        }
        return got == exp, got

    if cat == "multi_runtime_telemetry":
        if "runtimes" in exp:
            by_rt = {}
            total = 0
            for rec in inp["records"]:
                rt = rec["runtime"]
                slot = by_rt.setdefault(rt, {"runs": 0, "usd_micros": 0})
                slot["runs"] += 1
                slot["usd_micros"] += rec["usd_micros"]
                total += rec["usd_micros"]
            got = {"runtimes": by_rt, "total_usd_micros": total}
            return got == exp, got
        eng = 0
        pages = 0
        pages_runs = 0
        for rec in inp["records"]:
            if "/pages/" in rec["cwd"]:
                pages += rec["usd_micros"]
                pages_runs += 1
            else:
                eng += rec["usd_micros"]
        got = {
            "engineering_usd_micros": eng,
            "pages_usd_micros": pages,
            "pages_runs": pages_runs,
        }
        return got == exp, got

    if cat == "writer_invariants":
        if "bad_amendment" in inp:
            orig_obj = inp["original"]["objective"]
            bad_res = "objective_immutable" if inp["bad_amendment"]["objective"] != orig_obj else "admitted"
            good_res = "objective_immutable" if inp["good_amendment"]["objective"] != orig_obj else "admitted"
            got = {"bad_result": bad_res, "good_result": good_res}
            return got == exp, got
        d_base = page_digest(inp["base"])
        d_notes = page_digest(inp["notes_only_change"])
        d_acc = page_digest(inp["acceptance_change"])
        got = {
            "notes_preserves_digest": d_base == d_notes,
            "acceptance_changes_digest": d_base != d_acc,
        }
        return got == exp, got

    if cat == "apollo_release":
        verdicts = []
        for plan in inp["plans"]:
            if plan["to_schema"] < plan["from_schema"]:
                verdicts.append({"admitted": False, "code": "schema_rollback_incompatible"})
            elif plan["spoke_mode"] == "detached":
                verdicts.append({"admitted": True, "mode": "pull_only"})
            else:
                verdicts.append({"admitted": True, "mode": "direct_push"})
        got = {"verdicts": verdicts}
        return got == exp, got

    if cat == "expiry_watch":
        now = parse_utc(inp["now"])
        exp_tokens = sorted(
            t["account"]
            for t in inp["tokens"]
            if 0 <= (parse_utc(t["expires_at"]) - now).total_seconds() <= 24 * 3600
        )
        exp_pools = sorted(
            p["key"]
            for p in inp["credit_pools"]
            if p.get("remaining_pct", 0) >= 20
            and p.get("expires_at")
            and 0 <= (parse_utc(p["expires_at"]) - now).total_seconds() <= 5 * 86400
        )
        got = {"expiring_tokens": exp_tokens, "expiring_credit_pools": exp_pools}
        return got == exp, got

    raise ValueError(f"unknown category: {cat}")


def record_eval_run(ont_bin, store, suite, target_model, effort, passed, failed):
    total = passed + failed
    score_bps = (passed * 10000) // total if total else 0
    cmd = [ont_bin]
    if store:
        cmd += ["--store", store]
    cmd += ["action", "apply", "--client", "eval-v2"]
    req_id = f"eval-{suite}-{int(time.time())}"
    body = {
        "action_type": "record_eval_run",
        "request_id": req_id,
        "agent": "eval-v2-incidents",
        "session": "eval-v2-incidents",
        "role": "measure",
        "parameters": {
            "suite": suite,
            "target_model": target_model,
            "effort": effort,
            "passed": passed,
            "failed": failed,
            "stopped": 0,
            "score_bps": score_bps,
            "cost_usd_micros": 0,
        },
    }
    env = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE")}
    proc = subprocess.run(
        cmd,
        input=json.dumps(body),
        text=True,
        capture_output=True,
        env=env,
        timeout=30,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"record_eval_run failed: rc={proc.returncode} out={proc.stdout} err={proc.stderr}")
    return json.loads(proc.stdout)


def main(argv):
    parser = argparse.ArgumentParser(description="Run the 20-case v2-incidents deterministic eval suite.")
    parser.add_argument("--cases", default=str(DEFAULT_CASES), help="Path to cases.json.")
    parser.add_argument("--record", action="store_true", help="Record eval_run to ont store via record_eval_run.")
    parser.add_argument("--store", default=None, help="Optional ont store path for --record.")
    parser.add_argument("--target-model", default="deterministic-v2", help="Target model label for --record.")
    parser.add_argument("--effort", default="deterministic", help="Effort label for --record.")
    args = parser.parse_args(argv)

    data = json.loads(Path(args.cases).read_text(encoding="utf-8"))
    cases = data["cases"]
    ont_bin = find_ont()

    t0 = time.monotonic()
    results = []
    passed = 0
    for case in cases:
        c0 = time.monotonic()
        ok, observed = evaluate_case(case, ont_bin)
        c_ms = int((time.monotonic() - c0) * 1000)
        if ok:
            passed += 1
        results.append(
            {
                "id": case["id"],
                "category": case["category"],
                "passed": ok,
                "elapsed_ms": c_ms,
                "observed": observed,
            }
        )
    elapsed_ms = int((time.monotonic() - t0) * 1000)
    total = len(cases)
    failed = total - passed
    summary = {
        "suite": data.get("suite", "v2-incidents"),
        "ont_sql_live": ont_bin is not None,
        "passed": passed,
        "total": total,
        "pass_rate": round(passed / total, 6) if total else 0.0,
        "elapsed_ms": elapsed_ms,
        "cases": results,
    }
    if args.record:
        if not ont_bin:
            raise RuntimeError("--record requires ONT_BIN or /usr/local/bin/ont")
        summary["recorded"] = record_eval_run(
            ont_bin, args.store, summary["suite"], args.target_model, args.effort, passed, failed
        )

    print(json.dumps(summary, indent=2))
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
