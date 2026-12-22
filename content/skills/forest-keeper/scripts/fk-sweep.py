#!/usr/bin/env python3
"""One read-only pass over the host for the forest-keeper session.

It asks the store, the orchestrator, the deployment and the local files what needs attention and prints one JSON
report with the alerts first derived from those facts. The report is kept under REPORT_LIMIT_BYTES because it is read
into a session's context. It writes nothing. With --strict it exits 1 when any probe failed, so that a missing fact is
never read as a healthy one.
"""
import argparse
import fcntl
import json
import os
import re
import shutil
import subprocess
import sys
import time
from concurrent.futures import ThreadPoolExecutor
from datetime import datetime, timezone
from pathlib import Path

STATE_DIR = "/var/lib/agent-platform"
WORK_DIR = Path(os.environ.get("FK_WORK_DIR", "/root/workspace/work/ws-work-consolidation"))
RD = Path(os.environ.get("FK_REPO_DIR", "/root/workspace/platforms/lifecycle-platform"))
FREEZE_PATH = Path(os.environ.get("FK_FREEZE_PATH", "/var/lib/ontology-platform/ont/v2/schema-freeze.json"))
ADHOC_DIR = Path(os.environ.get("FK_ADHOC_DIR", f"{STATE_DIR}/runs/adhoc"))
LEDGER_DIR = Path(os.environ.get("FK_LEDGER_DIR", f"{STATE_DIR}/api"))
BUILD_LOCK = Path(f"{STATE_DIR}/build.lock")
DEPLOY_STATE = Path(f"{STATE_DIR}/deliver/deploy-state.json")
ARCHIVE_LOCK = Path(f"{STATE_DIR}/archive/lock")

REPORT_LIMIT_BYTES = 4096
LANE_TAG = re.compile(r"\[lane:(execution_order|design_intake|side_artifact|preference|stop)\]")
ANY_LANE_TAG = re.compile(r"\[lane:([^\]]+)\]")
RULE_NAME = re.compile(r"[A-Za-z0-9._:/#-]{1,128}")
# Repositories that were renamed; a unit may still carry the old name.
RENAMED_REPOSITORIES = {
    "park-kyungchan/agent-platform": "park-kyungchan/lifecycle-platform",
    "park-kyungchan/education-platform": "park-kyungchan/academy-platform",
}
# How restrictive each rule mode is. When two sources disagree, the more restrictive one wins.
MODE_RANK = {"active": 0, "muted": 1, "paused": 2, "disabled": 3}
ACTIVE_UNIT_STATES = ("draft", "ready", "running", "accepted")

# One query for the facts that no single store function returns together.
PG_SQL = """
SELECT json_build_object(
  'agent_sessions', (SELECT count(*) FROM work.object_agent_session),
  'automation_rules', (SELECT count(*) FROM work.object_automation_rule),
  'open_act_findings', (SELECT count(*) FROM work.object_finding WHERE state='open' AND severity='act'),
  'findings_by_state', coalesce((SELECT json_object_agg(state, c)
      FROM (SELECT state, count(*) c FROM work.object_finding GROUP BY 1) s), '{}'::json),
  'open_findings_by_age', coalesce((SELECT json_object_agg(b, c)
      FROM (SELECT CASE WHEN now()-first_seen_at::timestamptz < '24 hours' THEN 'lt_24h'
                        WHEN now()-first_seen_at::timestamptz < '7 days' THEN 'd1_to_d7'
                        WHEN now()-first_seen_at::timestamptz < '14 days' THEN 'd7_to_d14'
                        ELSE 'gt_14d' END b, count(*) c
            FROM work.object_finding WHERE state='open' GROUP BY 1) a), '{}'::json),
  'unrouted_readings', coalesce((SELECT json_agg(left(coalesce(reading, ''), 80))
      FROM work.object_request WHERE status='current' AND route IS NULL), '[]'::json),
  'quota_pools', coalesce((SELECT json_agg(json_build_object(
        'key', _key, 'provider', provider, 'remaining_pct', remaining_pct,
        'reserve_floor_pct', reserve_floor_pct, 'updated_at', updated_at) ORDER BY _key)
      FROM work.object_credit_pool WHERE _key LIKE 'quota-%'), '[]'::json),
  'main_red', coalesce((SELECT json_agg(json_build_object('key', _key, 'summary', left(summary, 120)) ORDER BY _key)
      FROM work.object_finding
      WHERE state='open' AND detector='watch:checks' AND summary LIKE 'main red %'), '[]'::json),
  'deliver_drift', coalesce((SELECT json_agg(json_build_object('key', _key, 'summary', left(summary, 120)) ORDER BY _key)
      FROM work.object_finding WHERE state='open' AND detector='watch:delivery'), '[]'::json),
  'active_units', coalesce((SELECT json_agg(json_build_object(
        'key', _key, 'intent', coalesce(intent::jsonb->>'native_key', ''),
        'repository', coalesce(repository, ''), 'state', state,
        'write_set', coalesce(write_set::jsonb, '[]'::jsonb),
        'depends_on', coalesce(depends_on::jsonb, '[]'::jsonb)) ORDER BY _key)
      FROM work.object_unit WHERE state IN ('draft', 'ready', 'running', 'accepted')), '[]'::json)
);
"""


def as_dict(value):
    return value if isinstance(value, dict) else {}


def run(argv, timeout=8):
    """Run a command and return (exit code, stdout, stderr). A command that cannot run returns code -1."""
    try:
        done = subprocess.run(argv, stdin=subprocess.DEVNULL, capture_output=True, text=True, timeout=timeout)
        return done.returncode, done.stdout.strip(), done.stderr.strip()
    except Exception as error:
        return -1, "", str(error)


def probe_error(probe, code, detail):
    return {"probe": probe, "code": code, "detail": str(detail)[:200]}


def parse_json(text):
    try:
        return json.loads(text)
    except Exception:
        return None


def parse_time(text):
    if not isinstance(text, str) or not text:
        return None
    try:
        return datetime.fromisoformat(text.replace("Z", "+00:00")).timestamp()
    except ValueError:
        return None


def _rj(probe, argv, timeout):
    """Run a command that answers one JSON object. Returns (object, None) or (None, probe error)."""
    code, out, err = run(argv, timeout)
    if code:
        return None, probe_error(probe, f"rc_{code}", err or out or "nz")
    answer = parse_json(out) if out.startswith("{") else None
    if isinstance(answer, dict):
        return answer, None
    return None, probe_error(probe, "parse_error", out[:120])


def check_lock_free(path):
    """Whether a lock file can be locked now. The lock is released at once."""
    path = Path(path)
    if not path.exists():
        return {"exists": False, "free": None}
    try:
        fd = os.open(str(path), os.O_RDONLY)
        try:
            fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            fcntl.flock(fd, fcntl.LOCK_UN)
            return {"exists": True, "free": True}
        except BlockingIOError:
            return {"exists": True, "free": False}
        finally:
            os.close(fd)
    except OSError as error:
        return {"exists": True, "free": None, "error": str(error)}


# Overlapping write sets between units that are not yet merged.

def repository_name(name):
    name = (name or "").strip()
    return RENAMED_REPOSITORIES.get(name, name)


def paths_overlap(a, b):
    """Equal patterns overlap, and so does a path under a pattern that ends in /**."""
    if a == b:
        return True
    if a.endswith("/**") and b[: len(a) - 2] == a[:-2]:
        return True
    return b.endswith("/**") and a[: len(b) - 2] == b[:-2]


def direct_dependencies(unit):
    keys = set()
    for entry in unit.get("depends_on") or []:
        key = entry if isinstance(entry, str) else as_dict(entry).get("native_key")
        if isinstance(key, str) and key:
            keys.add(key)
    return keys


def all_dependencies(direct, key):
    seen, pending = set(), list(direct.get(key, ()))
    while pending:
        current = pending.pop()
        if current not in seen:
            seen.add(current)
            pending += direct.get(current, ())
    return seen


def shared_documents():
    """Files that the policy lets several units of one repository write at the same time."""
    shared = {}
    try:
        policy = Path(os.environ.get("AP_POLICY_FILE", "/etc/agent-platform/policy.json")).read_text("utf-8")
    except OSError:
        return shared
    for repository, entry in as_dict(as_dict(parse_json(policy)).get("repositories")).items():
        documents = as_dict(entry).get("shared_docs")
        if isinstance(documents, list):
            shared.setdefault(repository_name(repository), set()).update(x for x in documents if isinstance(x, str))
    return shared


def write_overlaps(units, shared):
    """Split the overlapping pairs into those the dependency order already serialises and those it does not."""
    if units is None:
        return [], [], None
    if not isinstance(units, list):
        return [], [], probe_error("ov", "bad_shape", "list")
    active = [u for u in units if isinstance(u, dict) and u.get("state") in ACTIVE_UNIT_STATES and isinstance(u.get("key"), str)]
    direct = {u["key"]: direct_dependencies(u) for u in active}
    upstream = {key: all_dependencies(direct, key) for key in direct}
    writers = [
        (u, repository_name(u.get("repository")), [p for p in u.get("write_set") or [] if isinstance(p, str) and p])
        for u in active
        if u.get("write_set")
    ]
    writers.sort(key=lambda entry: entry[0]["key"])
    planned, concurrent = [], []
    for index, (a, repository_a, paths_a) in enumerate(writers):
        excluded = shared.get(repository_a, ())
        for b, repository_b, paths_b in writers[index + 1:]:
            if repository_a != repository_b:
                continue
            hits = sorted({x for x in paths_a for y in paths_b if paths_overlap(x, y) and x not in excluded and y not in excluded})
            if not hits:
                continue
            a_depends_on_b = b["key"] in upstream[a["key"]]
            b_depends_on_a = a["key"] in upstream[b["key"]]
            serialised = a_depends_on_b != b_depends_on_a
            downstream, first = (a, b) if a_depends_on_b else (b, a)
            # A dependent that is already ready or running before its upstream merged is not held back.
            held = serialised and (downstream["state"] not in ("ready", "running") or first["state"] == "merged")
            if held:
                reason = "depends_on"
            elif serialised:
                reason = "dep_active_before_upstream_merged"
            else:
                reason = "cycle" if a_depends_on_b else "unserialized"
            (planned if held else concurrent).append({
                "unit": a["key"], "other_unit": b["key"],
                "intent": a.get("intent", ""), "other_intent": b.get("intent", ""),
                "repository": repository_a, "state": a["state"], "other_state": b["state"],
                "pattern": hits[0], "patterns": hits, "reason": reason,
            })
    return planned, concurrent, None


# Probes.

def probe_herdr():
    if os.environ.get("HERDR_ENV") != "1":
        return [], None
    answer, error = _rj("herdr", ["herdr", "agent", "list"], 4)
    if error:
        return [], error
    agents = as_dict(as_dict(answer).get("result")).get("agents")
    if not isinstance(agents, list):
        return [], probe_error("herdr", "bad_shape", "list")
    return [
        {"name": a.get("name"), "pane_id": a.get("pane_id"), "tab_id": a.get("tab_id"),
         "status": a.get("agent_status"), "cwd": a.get("cwd")}
        for a in agents if isinstance(a, dict)
    ], None


def valid_rule_name(name):
    return isinstance(name, str) and bool(RULE_NAME.fullmatch(name))


def rule_mode(name, rule, effective, modes, paused, health):
    """The mode a rule runs in. An explicit effective mode wins; otherwise the most restrictive record does."""
    for source in (effective, health):
        if source.get(name) in MODE_RANK:
            return source[name]
    mode = modes.get(name) if modes.get(name) in MODE_RANK else None
    pause = paused.get(name)
    pause_mode = None
    if isinstance(pause, dict):
        pause_mode = pause.get("mode") if pause.get("mode") in MODE_RANK else "paused"
    if pause_mode is None:
        if mode in (None, "active"):
            return "active" if rule["enabled"] else "disabled"
        return mode
    if mode is None or MODE_RANK[pause_mode] > MODE_RANK[mode]:
        return pause_mode
    return mode


def p_orch():
    """The automation rules. Any answer whose shape cannot be trusted is a probe error, not an empty set."""
    status, error = _rj("orch", ["ap", "orchestrate", "status"], 8)
    if error:
        return {}, error

    def bad(what):
        return {}, probe_error("orch", "bad_rules_schema", what)

    rules, count = status.get("rules"), status.get("rules_count")
    if not isinstance(rules, list) or type(count) is not int or count != len(rules):
        return bad("rules")
    effective = as_dict(status.get("effective_modes"))
    modes = as_dict(status.get("rule_modes"))
    paused = as_dict(status.get("paused_rules"))
    health_rows = status.get("rule_health")
    health = {
        row["rule"]: row.get("effective_mode")
        for row in (health_rows if isinstance(health_rows, list) else [])
        if isinstance(row, dict) and isinstance(row.get("rule"), str)
    }
    disabled, resolved, automatic, stale, now = set(), {}, [], [], time.time()
    for rule in rules:
        name = rule.get("name") if isinstance(rule, dict) else None
        if not valid_rule_name(name) or type(rule.get("enabled")) is not bool:
            return bad("rule")
        mode = rule_mode(name, rule, effective, modes, paused, health)
        resolved[name] = mode
        state = str(rule.get("state") or "").lower()
        if mode != "active" or state in ("disabled", "paused", "auto_paused") or rule.get("paused") is True:
            disabled.add(name)
    if "disabled_rules" in status:
        listed = status["disabled_rules"]
        if not isinstance(listed, list) or not all(valid_rule_name(x) for x in listed):
            return bad("disabled")
        disabled.update(listed)
    if "disabled_rules_count" in status:
        listed_count = status["disabled_rules_count"]
        if type(listed_count) is not int or listed_count != len(disabled):
            return bad("count")
    for name, pause in sorted(paused.items()):
        if not valid_rule_name(name) or not isinstance(pause, dict):
            return bad("paused_rules")
        if pause.get("manual") is False:
            paused_at = pause.get("paused_at")
            since = parse_time(paused_at)
            age = None if since is None else int(now - since)
            item = {"rule": name, "mode": pause.get("mode"), "paused_at": paused_at, "age_s": age, "reason": pause.get("reason")}
            automatic.append(item)
            if age is None or age > 900:
                stale.append(item)
    owing = status.get("owing_use")
    return {
        "disabled_rules_count": len(disabled),
        "disabled_rules": sorted(disabled),
        "effective_modes": resolved,
        "owing_use": owing if isinstance(owing, dict) else None,
        "rules_count": count,
        "sessions_count": status.get("sessions_count", 0),
        "inbox_depth": status.get("inbox_depth", 0),
        "mode_conflicts": as_dict(status.get("mode_conflicts")),
        "paused_auto": automatic,
        "paused_auto_over_15m": stale,
    }, None


def owing_use_summary(owing):
    """The counts of merged units that owe a first use, and the names of only those somebody can act on now.

    Manual units older than the legacy cutoff are counted but not named: nothing is expected of them.
    """
    if not isinstance(owing, dict):
        return None
    summary = {key: value for key, value in owing.items() if not key.endswith("_units")}
    names = []
    for key in ("typed_use_check_units", "manual_post_cutoff_units"):
        names += [name for name in owing.get(key) or [] if name not in names]
    summary["actionable_units"] = names
    return summary


def quota_report(pg, pg_error):
    """Pools whose figure cannot be trusted, then those below their reserve floor. No pool at all is a failure."""
    if pg_error:
        return [], [], probe_error("quota", "pg_failed", pg_error["code"])
    pools = pg.get("quota_pools")
    if not isinstance(pools, list) or not pools:
        missing = [{"status": "missing", "reason": "no_quota_credit_pools"}]
        # Two lists: the report shortens each on its own.
        return missing, list(missing), probe_error("quota", "empty", "empty")
    unusable, low, now = [], [], time.time()
    for pool in pools:
        if not isinstance(pool, dict):
            unusable.append({"reason": "bad_row"})
            continue
        remaining, floor = pool.get("remaining_pct"), pool.get("reserve_floor_pct")
        updated = parse_time(pool.get("updated_at"))
        bad = not isinstance(remaining, (int, float)) or isinstance(remaining, bool) or not 0 <= remaining <= 100
        row = {"key": pool.get("key"), "provider": pool.get("provider"), "remaining_pct": remaining}
        if bad or updated is None or now - updated > 10800:
            unusable.append(dict(row, reason="unavailable_pct" if bad else "stale_pool"))
        elif isinstance(floor, (int, float)) and not isinstance(floor, bool) and remaining <= floor:
            low.append(dict(row, reserve_floor_pct=floor, reason="below_reserve_floor"))
    error = probe_error("quota", "pool_unavailable", f"{len(unusable)} bad") if unusable else None
    return unusable, low + unusable, error


def probe_function(name):
    answer, error = _rj(f"ont_fn:{name}", ["ont", "fn", name], 5)
    if error:
        return None, error
    rows = answer.get("answer")
    if not isinstance(rows, list):
        return None, probe_error(f"ont_fn:{name}", "bad_shape", "list")
    return len(rows), None


def delivered_commit(name):
    """The commit delivery installed: the one ap names, or for a source key the one the deploy state holds."""
    if len(name) != 64:
        return name
    state = json.loads(DEPLOY_STATE.read_text("utf-8"))
    return state["target_commit" if state["state"] == "committed" else "from_commit"]


def probe_parity():
    """Whether delivery installed origin/main. Unknown (None) when either side cannot be read."""
    ap_code, version, ap_error = run(["ap", "--version"], 4)
    git_code, head, git_error = run(["git", "-C", str(RD), "rev-parse", "--short", "origin/main"], 4)
    errors = [
        probe_error(f"parity:{name}", f"rc_{code}", error or "")
        for name, code, out, error in (("ap", ap_code, version, ap_error), ("git", git_code, head, git_error))
        if code or not out
    ]
    installed = ""
    if not ap_code and version:
        try:
            installed = delivered_commit(version.split()[-1])[:8]
        except (OSError, ValueError, KeyError, TypeError) as error:
            errors.append(probe_error("parity:ap", "deploy_state", error))
    return {
        "ap_sha": installed,
        "origin_main": head if not git_code else "",
        "installed_matches_main": None if errors else head.startswith(installed[:7]),
    }, errors


def read_lines(path):
    return path.read_text("utf-8", "replace").splitlines()


def probe_files():
    """Headless runs that have gone quiet, and how many batch results each ledger has settled."""
    now, silent, settled, errors = time.time(), [], {}, []
    for log in ADHOC_DIR.glob("*.jsonl") if ADHOC_DIR.is_dir() else ():
        try:
            age = int(now - log.stat().st_mtime)
            if 180 < age < 1800 and not any((parse_json(line) or {}).get("event") == "result" for line in read_lines(log)[-5:]):
                silent.append({"log": log.name, "silent_s": age})
        except OSError as error:
            errors.append(probe_error("adhoc", "read_error", f"{log.name}:{error}"))
    for name in ("vertex-ledger.jsonl", "claude-ledger.jsonl"):
        ledger = LEDGER_DIR / name
        if not ledger.is_file():
            continue
        keys = set()
        try:
            lines = [line for line in read_lines(ledger) if line.strip()]
            for index, line in enumerate(lines):
                try:
                    row = json.loads(line)
                    if row.get("event") in ("settle", "settled") and row.get("rid"):
                        keys.add(row["rid"])
                except ValueError as error:
                    # The last line may still be being written.
                    if index < len(lines) - 1:
                        errors.append(probe_error(f"ledger:{name}", "parse_error", error))
        except OSError as error:
            errors.append(probe_error(f"ledger:{name}", "read_error", error))
        settled[name] = len(keys)
    return {"silent_adhoc_logs": silent, "settled_batch_keys": settled}, errors


def lane_report(readings):
    unclassified, invalid = 0, []
    for reading in readings or []:
        tag = ANY_LANE_TAG.search(reading or "")
        if not tag:
            unclassified += 1
        elif not LANE_TAG.search(reading or ""):
            invalid.append(tag.group(0))
    return {"unclassified": unclassified, "invalid_tags": invalid}


def json_probe(name, argv, timeout):
    def probe():
        answer, error = _rj(name, argv, timeout)
        return answer or {}, error
    return probe


def run_probes(errors):
    """Run the slow probes side by side. A probe that raises is recorded and answers its empty default."""
    probes = [
        ("herdr", probe_herdr, ([], None)),
        ("brief", json_probe("brief", ["ap", "status", "--sql-brief"], 10), ({}, None)),
        ("orch", p_orch, ({}, None)),
        ("pg17", json_probe("pg17", ["docker", "exec", "--user", "postgres", "ap-pg", "psql", "-U", "postgres", "-d", "corpus", "-Atc", PG_SQL], 6), ({}, None)),
        ("parity", probe_parity, ({"ap_sha": "", "origin_main": "", "installed_matches_main": None}, [])),
        ("ont_fn:sql_units_owing_use", lambda: probe_function("sql_units_owing_use"), (None, None)),
        ("ont_fn:sql_write_set_overlap", lambda: probe_function("sql_write_set_overlap"), (None, None)),
    ]
    answers = []
    with ThreadPoolExecutor(8) as pool:
        futures = [pool.submit(probe) for _, probe, _ in probes]
        for (name, _, default), future in zip(probes, futures):
            try:
                answers.append(future.result())
            except Exception as error:
                errors.append(probe_error(name, "exception", error))
                answers.append(default)
    return answers


def shortened(value, keep=3):
    """A copy of an alert detail whose lists keep their first entries and say how many more there are."""
    if isinstance(value, dict):
        return {key: shortened(child, keep) for key, child in value.items()}
    if isinstance(value, list):
        kept = [shortened(child, keep) for child in value[:keep]]
        return kept + [f"and {len(value) - keep} more"] if len(value) > keep else kept
    return value


def build_alerts(facts):
    alerts = []
    for severity, code, condition, detail in facts:
        if condition:
            alerts.append({"severity": severity, "code": code, "detail": shortened(detail)})
    return alerts


def trimmable_lists(value, path=""):
    """Every list in the report that may be shortened. The alerts, probe errors and disabled rules are never shortened."""
    if isinstance(value, dict):
        for key, child in value.items():
            if key not in ("alerts", "probe_errors", "disabled_rules"):
                yield from trimmable_lists(child, f"{path}.{key}" if path else key)
    elif isinstance(value, list):
        if value:
            yield path, value
        for child in value:
            yield from trimmable_lists(child, path)


def render(report):
    """Serialise the report. If it is too long, drop entries from the longest list and say how many."""
    omitted = {}
    while True:
        text = json.dumps(report, ensure_ascii=False)
        if len(text.encode()) < REPORT_LIMIT_BYTES:
            return text
        lists = list(trimmable_lists(report))
        if not lists:
            return text
        path, longest = max(lists, key=lambda entry: len(json.dumps(entry[1], ensure_ascii=False)))
        longest.pop()
        omitted[path] = omitted.get(path, 0) + 1
        report["omitted"] = omitted


def main(argv=None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--strict", action="store_true", help="exit 1 when any probe failed")
    args = parser.parse_args(argv)
    started, errors = time.monotonic(), []

    ((agents, herdr_error), (brief, brief_error), (orch, orch_error), (pg, pg_error),
     (parity, parity_errors), (owing_count, owing_error), (overlap_count, overlap_error)) = run_probes(errors)
    quota_issues, quota_alerts, quota_error = quota_report(pg, pg_error)
    planned, concurrent, overlap_shape_error = write_overlaps(None if pg_error else pg.get("active_units"), shared_documents())
    adhoc, file_errors = probe_files()
    errors += [e for e in (herdr_error, brief_error, orch_error, pg_error, owing_error, overlap_error, quota_error, overlap_shape_error) if e]
    errors += parity_errors + file_errors

    freeze = {}
    if FREEZE_PATH.exists():
        try:
            freeze = as_dict(json.loads(FREEZE_PATH.read_text("utf-8")))
        except Exception as error:
            errors.append(probe_error("freeze", "parse_error", error))
    try:
        usage = shutil.disk_usage("/")
        used_pct, free_gib = round(usage.used / usage.total * 100, 1), round(usage.free / 1024**3, 1)
    except OSError as error:
        used_pct, free_gib = -1.0, -1.0
        errors.append(probe_error("disk", "os_error", error))
    worktrees = WORK_DIR / "wt"
    worktree_count = len(list(worktrees.iterdir())) if worktrees.is_dir() else 0
    locks = {"build_lock": check_lock_free(BUILD_LOCK), "archive_lock": check_lock_free(ARCHIVE_LOCK)}
    errors += [probe_error(f"lock:{name}", "os_error", lock["error"]) for name, lock in locks.items() if lock.get("error")]

    findings = pg.get("deliver_drift") if isinstance(pg.get("deliver_drift"), list) else []
    behind = parity["installed_matches_main"] is False
    drift = {
        "drifted": bool(behind or findings),
        "installed_behind_main": behind,
        "ap_sha": parity["ap_sha"],
        "delivery_findings": findings,
        "origin_main": parity["origin_main"],
    }
    lanes = lane_report(pg.get("unrouted_readings", []))
    idle_leads = [a["name"] for a in agents if a["status"] == "idle" and a["cwd"] == str(WORK_DIR)]
    silent = adhoc["silent_adhoc_logs"]
    alerts = build_alerts([
        ("high", "probe_failed", errors, errors),
        ("high", "idle_lead_with_open_act_work", idle_leads and pg.get("open_act_findings"), idle_leads),
        ("high", "session_liveness_untracked_in_store", pg.get("agent_sessions") == 0 and agents and not pg_error, len(agents)),
        ("high", "silent_headless_run_log", silent, silent),
        ("high", "services_unhealthy", brief.get("services_unhealthy"), brief.get("services")),
        ("high", "build_lock_contended", locks["build_lock"]["free"] is False, str(BUILD_LOCK)),
        ("high", "concurrent_write_set_overlaps", concurrent, concurrent),
        ("high", "orchestrate_rules_disabled", orch.get("disabled_rules_count"), orch.get("disabled_rules", [])),
        ("high", "main_ci_red", pg.get("main_red"), pg.get("main_red")),
        ("medium", "root_disk_above_80pct", used_pct >= 80, f"{used_pct}% ({free_gib} GiB free, wt={worktree_count})"),
        ("medium", "quota_probe_unavailable", quota_issues, quota_issues),
        ("medium", "quota_window_alert", quota_alerts, quota_alerts),
        ("medium", "invalid_lane_tag", lanes["invalid_tags"], lanes["invalid_tags"]),
        ("medium", "installed_behind_main", behind, parity),
        ("medium", "deliver_drift_or_lag", drift["drifted"], drift),
    ])
    alerts += [{"severity": "high", "code": "rule_paused_auto_over_15m", "detail": item} for item in orch.get("paused_auto_over_15m") or []]

    # The unit names owed a use are reported once, in backlog.owing_use_summary.
    owing = owing_use_summary(orch.pop("owing_use", None))
    brief_overlaps = brief.get("write_set_overlaps")
    moved = ("unrouted_readings", "findings_by_state", "open_findings_by_age", "quota_pools", "active_units", "deliver_drift")
    report = {
        "observed_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "elapsed_ms": int((time.monotonic() - started) * 1000),
        "parity": parity,
        "schema_freeze_until": freeze.get("soak_until"),
        "disk_root": {"used_pct": used_pct, "free_gib": free_gib, "wt_dirs": worktree_count},
        "locks": locks,
        "orch": orch,
        "pg17": {key: value for key, value in pg.items() if key not in moved},
        "backlog": {
            "write_set_overlaps": overlap_count,
            "planned_dag_overlaps": len(planned),
            "concurrent_write_set_overlaps": len(concurrent),
            "findings_by_state": pg.get("findings_by_state", {}),
            "open_findings_by_age": pg.get("open_findings_by_age", {}),
            "units_owing_use": owing_count,
            "owing_use_summary": owing,
            **{key: as_dict(owing).get(key) for key in ("actionable_owing_use", "manual_legacy_grandfathered", "manual_post_cutoff_owing")},
        },
        "brief": {
            **{key: brief.get(key) for key in ("active_holds", "open_findings", "services_unhealthy")},
            "write_set_overlaps": len(brief_overlaps) if isinstance(brief_overlaps, list) else 0,
        },
        "herdr_agents": agents,
        "adhoc": adhoc,
        "lanes": lanes,
        "quota_issues": quota_issues,
        "probe_errors": errors,
        "alerts": alerts,
        "deliver_drift_or_lag": drift,
        "planned_dag_overlaps": planned,
        "concurrent_write_set_overlaps": concurrent,
        "quota_window_alert": quota_alerts,
        "quota_pools": pg.get("quota_pools", []),
    }
    exit_code = int(args.strict and bool(errors))
    print(render(report))
    return exit_code


if __name__ == "__main__":
    sys.exit(main())
