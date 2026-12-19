#!/usr/bin/env python3
"""Parallel Phase-0 Forest Keeper sweep (read-only, stdlib only, <1.5s target).

Combines live host liveness/disk/lock/quota/parity checks with PG17/CLI work
store reads, [lane:<name>] validation, and settled batch-key ledger checks.
Never mutates any repo, store, lock, pane, or tab.
"""
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
import fcntl
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import time

WORK_DIR = Path(os.environ.get("FK_WORK_DIR", "/root/workspace/work/ws-work-consolidation"))
REPO_DIR = Path(os.environ.get("FK_REPO_DIR", "/root/workspace/platforms/lifecycle-platform"))
FREEZE_PATH = Path(os.environ.get("FK_FREEZE_PATH", "/var/lib/ontology-platform/ont/v2/schema-freeze.json"))
ADHOC_DIR = Path(os.environ.get("FK_ADHOC_DIR", "/var/lib/agent-platform/runs/adhoc"))
LEDGER_DIR = Path(os.environ.get("FK_LEDGER_DIR", "/var/lib/agent-platform/api"))
LANE_RE = re.compile(r"\[lane:(execution_order|design_intake|side_artifact|preference|stop)\]")
ANY_LANE_RE = re.compile(r"\[lane:([^\]]+)\]")


def run(argv, timeout=8):
    try:
        cp = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)
        return cp.returncode, cp.stdout.strip(), cp.stderr.strip()
    except Exception as exc:
        return -1, "", str(exc)


def check_lock_free(path):
    p = Path(path)
    if not p.exists():
        return {"exists": False, "free": None}
    try:
        fd = os.open(str(p), os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fd, fcntl.LOCK_UN)
            return {"exists": True, "free": True}
        except BlockingIOError:
            return {"exists": True, "free": False}
        finally:
            os.close(fd)
    except OSError as exc:
        return {"exists": True, "free": None, "error": str(exc)}


def probe_herdr():
    agents = []
    if os.environ.get("HERDR_ENV") == "1":
        rc, out, _ = run(["herdr", "agent", "list"], timeout=4)
        if rc == 0 and out:
            try:
                for a in json.loads(out).get("result", {}).get("agents", []):
                    agents.append({
                        "name": a.get("name"),
                        "pane_id": a.get("pane_id"),
                        "tab_id": a.get("tab_id"),
                        "status": a.get("agent_status"),
                        "cwd": a.get("cwd"),
                    })
            except Exception:
                pass
    return agents


def _safe_json(text):
    try:
        return json.loads(text)
    except (ValueError, TypeError):
        return None


def probe_brief():
    rc, out, _ = run(["ap", "status", "--sql-brief"], timeout=10)
    data = _safe_json(out) if rc == 0 and out.startswith("{") else None
    return data if isinstance(data, dict) else {}


def probe_quota():
    rc, out, _ = run(["ap", "status", "--quota"], timeout=15)
    issues = []
    if rc == 0 and out.startswith("{"):
        data = _safe_json(out)
        for row in (data or {}).get("accounts", []):
            if row.get("status") not in ("live", "observed"):
                issues.append({
                    "runtime": row.get("runtime"),
                    "account": row.get("account"),
                    "status": row.get("status"),
                    "reason": row.get("reason"),
                })
    return issues


def probe_orch():
    rc, out, _ = run(["ap", "orchestrate", "status"], timeout=8)
    if rc == 0 and out.startswith("{"):
        d = _safe_json(out) or {}
        return {
            "rules_count": d.get("rules_count", 0),
            "sessions_count": d.get("sessions_count", 0),
            "inbox_depth": d.get("inbox_depth", 0),
        }
    return {}


def probe_pg():
    sql = (
        "SELECT json_build_object("
        "'agent_sessions', (SELECT count(*) FROM work.object_agent_session),"
        "'automation_rules', (SELECT count(*) FROM work.object_automation_rule),"
        "'open_act_findings', (SELECT count(*) FROM work.object_finding WHERE state='open' AND severity='act'),"
        "'findings_by_state', coalesce((SELECT json_object_agg(state, cnt) FROM (SELECT state, count(*) AS cnt FROM work.object_finding GROUP BY state) s), '{}'::json),"
        "'open_findings_by_age', coalesce((SELECT json_object_agg(bucket, cnt) FROM (SELECT CASE WHEN (now() - first_seen_at::timestamptz) < interval '24 hours' THEN 'lt_24h' WHEN (now() - first_seen_at::timestamptz) < interval '7 days' THEN 'd1_to_d7' WHEN (now() - first_seen_at::timestamptz) < interval '14 days' THEN 'd7_to_d14' ELSE 'gt_14d' END AS bucket, count(*) AS cnt FROM work.object_finding WHERE state='open' GROUP BY 1) a), '{}'::json),"
        "'unrouted_readings', coalesce((SELECT json_agg(left(coalesce(reading,''), 80)) FROM work.object_request WHERE status='current' AND route IS NULL), '[]'::json)"
        ");"
    )
    rc, out, _ = run(
        ["docker", "exec", "--user", "postgres", "ap-pg", "psql", "-U", "postgres", "-d", "corpus", "-Atc", sql],
        timeout=6,
    )
    data = _safe_json(out) if rc == 0 and out.startswith("{") else None
    return data if isinstance(data, dict) else {}


def probe_ont_fn_count(name):
    rc, out, _ = run(["ont", "fn", name], timeout=5)
    if rc == 0 and out.startswith("{"):
        data = _safe_json(out)
        if isinstance(data, dict) and isinstance(data.get("answer"), list):
            return len(data["answer"])
    return None


def probe_git_parity():
    _, ap_ver, _ = run(["ap", "--version"], timeout=4)
    _, git_tip, _ = run(["git", "-C", str(REPO_DIR), "rev-parse", "--short", "origin/main"], timeout=4)
    ap_sha = ap_ver.split()[-1][:8] if ap_ver else ""
    return {
        "ap_sha": ap_sha,
        "origin_main": git_tip,
        "installed_matches_main": bool(git_tip and ap_sha.startswith(git_tip[:7])),
    }


def probe_adhoc_and_batches():
    now_ts = time.time()
    silent_logs = []
    if ADHOC_DIR.is_dir():
        for p in ADHOC_DIR.glob("*.jsonl"):
            try:
                age_s = int(now_ts - p.stat().st_mtime)
                if 180 < age_s < 1800:
                    tail = p.read_text(encoding="utf-8", errors="replace").splitlines()[-5:]
                    has_res = any((_safe_json(line) or {}).get("event") == "result" for line in tail)
                    if not has_res:
                        silent_logs.append({"log": p.name, "silent_s": age_s})
            except OSError:
                pass
    batch_settled = {}
    for name in ("vertex-ledger.jsonl", "claude-ledger.jsonl"):
        lp = LEDGER_DIR / name
        if not lp.is_file():
            continue
        rids = set()
        try:
            for line in lp.read_text(encoding="utf-8", errors="replace").splitlines():
                line = line.strip()
                if not line:
                    continue
                obj = json.loads(line)
                if obj.get("event") in ("settle", "settled") and obj.get("rid"):
                    rids.add(obj["rid"])
        except Exception:
            pass
        batch_settled[name] = len(rids)
    return {"silent_adhoc_logs": silent_logs, "settled_batch_keys": batch_settled}


def validate_lanes(readings):
    invalid = []
    unclassified = 0
    for r in readings or []:
        text = r or ""
        m_any = ANY_LANE_RE.search(text)
        if not m_any:
            unclassified += 1
        elif not LANE_RE.search(text):
            invalid.append(m_any.group(0))
    return {"unclassified": unclassified, "invalid_tags": invalid}


def main():
    t0 = time.monotonic()
    with ThreadPoolExecutor(max_workers=8) as ex:
        f_herdr = ex.submit(probe_herdr)
        f_brief = ex.submit(probe_brief)
        f_quota = ex.submit(probe_quota)
        f_orch = ex.submit(probe_orch)
        f_pg = ex.submit(probe_pg)
        f_git = ex.submit(probe_git_parity)
        f_owing = ex.submit(probe_ont_fn_count, "sql_units_owing_use")
        f_overlap = ex.submit(probe_ont_fn_count, "sql_write_set_overlap")
        agents = f_herdr.result()
        brief = f_brief.result()
        quota_issues = f_quota.result()
        orch = f_orch.result()
        pg = f_pg.result()
        parity = f_git.result()
        owing_count = f_owing.result()
        overlap_count = f_overlap.result()

    adhoc = probe_adhoc_and_batches()
    freeze = json.loads(FREEZE_PATH.read_text()) if FREEZE_PATH.exists() else {}
    du = shutil.disk_usage("/")
    disk_pct = round((du.used / du.total) * 100, 1)
    disk_free_gib = round(du.free / (1024 ** 3), 1)
    wt_dir = WORK_DIR / "wt"
    wt_dirs = len(list(wt_dir.iterdir())) if wt_dir.is_dir() else 0
    locks = {
        "build_lock": check_lock_free("/var/lib/agent-platform/build.lock"),
        "archive_lock": check_lock_free("/var/lib/agent-platform/archive/lock"),
    }
    lanes = validate_lanes(pg.get("unrouted_readings", []))

    alerts = []
    idle_leads = [a for a in agents if a["status"] == "idle" and a["cwd"] == str(WORK_DIR)]
    if idle_leads and pg.get("open_act_findings", 0) > 0:
        alerts.append({"severity": "high", "code": "idle_lead_with_open_act_work", "detail": [a["name"] for a in idle_leads]})
    if pg.get("agent_sessions", 0) == 0 and agents:
        alerts.append({"severity": "high", "code": "session_liveness_untracked_in_store", "detail": len(agents)})
    if adhoc["silent_adhoc_logs"]:
        alerts.append({"severity": "high", "code": "silent_headless_run_log", "detail": adhoc["silent_adhoc_logs"]})
    if brief.get("services_unhealthy", 0) > 0:
        alerts.append({"severity": "high", "code": "services_unhealthy", "detail": brief.get("services")})
    if disk_pct >= 80.0:
        alerts.append({"severity": "medium", "code": "root_disk_above_80pct", "detail": f"{disk_pct}% ({disk_free_gib} GiB free, wt={wt_dirs})"})
    if locks["build_lock"].get("free") is False:
        alerts.append({"severity": "high", "code": "build_lock_contended", "detail": "/var/lib/agent-platform/build.lock"})
    if quota_issues:
        alerts.append({"severity": "medium", "code": "quota_probe_unavailable", "detail": quota_issues})
    if lanes["invalid_tags"]:
        alerts.append({"severity": "medium", "code": "invalid_lane_tag", "detail": lanes["invalid_tags"]})
    if not parity["installed_matches_main"]:
        alerts.append({"severity": "medium", "code": "installed_behind_main", "detail": parity})

    out = {
        "observed_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "elapsed_ms": int((time.monotonic() - t0) * 1000),
        "parity": parity,
        "schema_freeze_until": freeze.get("soak_until"),
        "disk_root": {"used_pct": disk_pct, "free_gib": disk_free_gib, "wt_dirs": wt_dirs},
        "locks": locks,
        "orch": orch,
        "pg17": {k: v for k, v in pg.items() if k not in ("unrouted_readings", "findings_by_state", "open_findings_by_age")},
        "backlog": {
            "units_owing_use": owing_count,
            "write_set_overlaps": overlap_count,
            "findings_by_state": pg.get("findings_by_state", {}),
            "open_findings_by_age": pg.get("open_findings_by_age", {}),
        },
        "brief": {
            "active_holds": brief.get("active_holds"),
            "open_findings": brief.get("open_findings"),
            "services_unhealthy": brief.get("services_unhealthy"),
            "write_set_overlaps": len(brief.get("write_set_overlaps", [])),
        },
        "herdr_agents": agents,
        "adhoc": adhoc,
        "lanes": lanes,
        "quota_issues": quota_issues,
        "alerts": alerts,
    }
    print(json.dumps(out, indent=2, ensure_ascii=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
