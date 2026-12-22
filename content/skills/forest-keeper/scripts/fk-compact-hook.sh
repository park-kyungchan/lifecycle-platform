#!/bin/sh
# SessionStart[compact] hook of the forest-keeper session (Session A): after a compaction it runs fk-sweep.py and
# prints a short summary of the report, so the session starts again from current facts. With --strict it skips the
# session gate and exits 1 on any failed or incomplete sweep. The program is given with -c, so that standard input
# stays the hook JSON; it therefore contains no single quote.
exec python3 -I -c '
import json
import os
import re
import selectors
import signal
import subprocess
import sys
import time

STRICT = "--strict" in sys.argv[2:]
SCRIPT_DIR = os.path.dirname(os.path.realpath(sys.argv[1]))
MAX_HOOK_INPUT = 65536
MAX_STDOUT = 1048576
MAX_STDERR = 4194304


def env_number(name, default, low, high):
    value = os.environ.get(name, "")
    return max(low, min(high, int(value, 10))) if re.fullmatch(r"\d+", value) else default


def bounded(value, low=0, high=999999):
    return max(low, min(high, value)) if type(value) is int else 0


def integer(value):
    return value if type(value) is int else None


def token(value, length=64):
    """Text reduced to a harmless identifier, so that nothing from a probe is read as an instruction."""
    return re.sub(r"[^A-Za-z0-9._:-]+", "_", str(value or ""))[:length] or "unknown"


# The session gate: the summary is only for the forest-keeper session in a harness task directory.

def herdr_names_this_pane(cwd):
    pane = os.environ.get("HERDR_PANE_ID", "")
    if os.environ.get("HERDR_ENV") != "1" or not pane:
        return False
    try:
        listed = subprocess.run([os.environ.get("HERDR_BIN", "herdr"), "agent", "list"],
                                stdin=subprocess.DEVNULL, capture_output=True, timeout=0.5)
        if listed.returncode or len(listed.stdout) > 262144:
            return False
        agents = json.loads(listed.stdout.decode()).get("result", {}).get("agents")
        if not isinstance(agents, list):
            return False
        return any(
            isinstance(a, dict) and a.get("pane_id") == pane and a.get("name") == "forest-keeper"
            and isinstance(a.get("cwd"), str) and a["cwd"] and os.path.realpath(a["cwd"]) == cwd
            for a in agents)
    except Exception:
        return False


def gate_admits():
    """True only for a compaction of the forest-keeper session itself: not a subagent, a headless run or plan mode."""
    raw = None if sys.stdin.isatty() else sys.stdin.buffer.read(MAX_HOOK_INPUT + 1)
    if not raw or len(raw) > MAX_HOOK_INPUT:
        return False
    try:
        hook = json.loads(raw.decode("utf-8"))
    except Exception:
        return False
    if not isinstance(hook, dict) or hook.get("agent_id") or os.environ.get("AP_ADHOC_ROLE"):
        return False
    if hook.get("hook_event_name") != "SessionStart" or hook.get("source") != "compact":
        return False
    mode, cwd = hook.get("permission_mode"), hook.get("cwd")
    if mode is not None and (not isinstance(mode, str) or mode == "plan"):
        return False
    if not isinstance(cwd, str) or not os.path.isdir(cwd):
        return False
    real = os.path.realpath(cwd)
    parts = real.split("/")
    if len(parts) < 5 or parts[:4] != ["", "root", "workspace", "work"]:
        return False
    if not re.match(r"^ws-[A-Za-z0-9._-]+$", parts[4]):
        return False
    declared = os.environ.get("AP_FK_SESSION") == "1" and os.environ.get("AP_FK_ROLE") == "forest-keeper"
    return herdr_names_this_pane(real) or declared


# The sweep runs in its own process group, with a time limit and a limit on what is read from it.

def capture_sweep(timeout):
    """Return (status, exit code, standard output) of one sweep."""
    command = [sys.executable, "-I", os.environ.get("FK_SWEEP_BIN", SCRIPT_DIR + "/fk-sweep.py")]
    if STRICT:
        command.append("--strict")
    child = subprocess.Popen(command, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=subprocess.PIPE,
                             start_new_session=True)
    selector = selectors.DefaultSelector()
    for stream, name in ((child.stdout, "out"), (child.stderr, "err")):
        os.set_blocking(stream.fileno(), False)
        selector.register(stream, selectors.EVENT_READ, name)

    def signal_group(number):
        try:
            os.killpg(child.pid, number)
        except ProcessLookupError:
            pass

    output, error_bytes, status = bytearray(), 0, "ok"
    deadline = time.monotonic() + timeout
    while selector.get_map() and status == "ok":
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            status = "timeout"
            signal_group(signal.SIGTERM)
            break
        for key, _ in selector.select(min(remaining, 0.2)):
            try:
                chunk = os.read(key.fd, 16384)
            except BlockingIOError:
                continue
            except OSError:
                selector.unregister(key.fileobj)
                continue
            if not chunk:
                selector.unregister(key.fileobj)
                continue
            if key.data == "out" and len(output) + len(chunk) <= MAX_STDOUT:
                output.extend(chunk)
                continue
            if key.data == "err":
                error_bytes += len(chunk)
                if error_bytes <= MAX_STDERR:
                    continue
            status = "capture_overflow"
            signal_group(signal.SIGTERM)
            selector.unregister(key.fileobj)
    selector.close()
    if status == "ok":
        return status, child.wait(2), output
    try:
        child.wait(2)
    except subprocess.TimeoutExpired:
        signal_group(signal.SIGKILL)
        child.wait(2)
        if status == "timeout":
            status = "killed"
    if status == "killed":
        return status, 137, output
    if status == "timeout":
        return status, 124, output
    return status, child.returncode or 1, output


def refuse_constant(value):
    raise ValueError(value)


def parse_report(output):
    """The report, or None when it lacks what every sweep report holds."""
    try:
        report = json.loads(output.decode(), parse_constant=refuse_constant)
    except Exception:
        return None
    if not isinstance(report, dict) or not isinstance(report.get("observed_at"), str) or not report["observed_at"]:
        return None
    if not all(isinstance(report.get(k), dict) for k in ("parity", "brief", "orch")):
        return None
    if not all(isinstance(report.get(k), list) for k in ("alerts", "probe_errors")):
        return None
    return report


def summarise(status, code, report):
    def member(source, key, default):
        value = source.get(key, default)
        return value if isinstance(value, type(default)) else default

    report_or_empty = report or {}
    brief = member(report_or_empty, "brief", {})
    backlog = member(report_or_empty, "backlog", {})
    orch = member(report_or_empty, "orch", {})
    parity = member(report_or_empty, "parity", {})
    disk = member(report_or_empty, "disk_root", {})
    locks = member(report_or_empty, "locks", {})
    order = {"high": 0, "medium": 1, "low": 2}
    alerts = sorted(
        ({"severity": token(a.get("severity"), 12), "code": token(a.get("code"))}
         for a in member(report_or_empty, "alerts", []) if isinstance(a, dict)),
        key=lambda a: order.get(a["severity"], 3))
    probe_errors = [{"probe": token(e.get("probe")), "code": token(e.get("code"))}
                    for e in member(report_or_empty, "probe_errors", []) if isinstance(e, dict)]
    disabled = [token(x) for x in member(orch, "disabled_rules", []) if isinstance(x, str)]
    probe_failed = any(a["code"] == "probe_failed" for a in alerts)
    if status == "ok" and (probe_errors or probe_failed or code):
        status = "degraded"
    overlaps = brief.get("write_set_overlaps")
    if type(overlaps) is int:
        overlap_count = overlaps
    elif isinstance(overlaps, list):
        overlap_count = len(overlaps)
    else:
        overlap_count = integer(backlog.get("write_set_overlaps"))
    installed, main = parity.get("ap_sha"), parity.get("origin_main")
    matches, used = parity.get("installed_matches_main"), disk.get("used_pct")
    summary = {
        "hook": "fk-compact-hook",
        "hook_status": status,
        "sweep_rc": code,
        "observed_at": token(report["observed_at"], 32) if report else None,
        "brief": {
            "active_holds": integer(brief.get("active_holds")),
            "open_findings": integer(brief.get("open_findings")),
            "owing_use": integer(backlog.get("units_owing_use")),
            "overlaps": overlap_count,
        },
        "orch": {
            "rules_count": integer(orch.get("rules_count")),
            "sessions_count": integer(orch.get("sessions_count")),
            "inbox_depth": integer(orch.get("inbox_depth")),
            "disabled_rules_count": len(disabled),
            "disabled_rules": disabled,
        },
        "alerts": alerts,
        "probe_errors": probe_errors,
        "parity": {
            "installed_matches_main": matches if isinstance(matches, bool) else None,
            "ap_sha": token(installed, 16) if installed else "",
            "origin_main": token(main, 16) if main else "",
        },
        "disk_root_pct": used if isinstance(used, (int, float)) and not isinstance(used, bool) else None,
        "locks_count": len(locks),
        "omitted_alerts_count": 0,
        "omitted_probe_errors_count": 0,
        "omitted_disabled_rules_count": 0,
        "truncated": False,
        "critical_overflow": False,
    }
    emergency = {
        "hook": "fk-compact-hook",
        "sweep_rc": bounded(code, -999, 999),
        "active_holds": bounded(brief.get("active_holds")),
        "alerts_count": bounded(len(alerts)),
        "probe_errors_count": bounded(len(probe_errors)),
        "disabled_rules_count": bounded(len(disabled)),
        "critical_overflow": True,
        "truncated": True,
        "action": "run_fk_sweep_manually",
    }
    return summary, emergency, bool(probe_errors or probe_failed)


def encode(value):
    return (json.dumps(value, ensure_ascii=False, separators=(",", ":")) + "\n").encode()


def fit(summary, emergency, limit):
    """Shorten the summary to the limit: first drop minor members, then list entries, then give only counts."""
    text = encode(summary)
    if len(text) > limit:
        for key in ("parity", "disk_root_pct", "locks_count", "observed_at"):
            summary.pop(key, None)
        summary["truncated"] = True
        text = encode(summary)
    for entries, counter in ((summary["orch"]["disabled_rules"], "omitted_disabled_rules_count"),
                             (summary["probe_errors"], "omitted_probe_errors_count"),
                             (summary["alerts"], "omitted_alerts_count")):
        while len(text) > limit and entries:
            entries.pop()
            summary[counter] += 1
            text = encode(summary)
    if len(text) <= limit:
        return summary, text
    emergency["hook_status"] = "degraded" if summary["hook_status"] == "ok" else summary["hook_status"]
    return emergency, encode(emergency)


def main():
    if not STRICT and not gate_admits():
        return 0
    timeout = env_number("FK_COMPACT_TIMEOUT_S", 8, 1, 8)
    limit = env_number("FK_COMPACT_MAX_BYTES", 4096, 512, 4096)
    status, code, output = capture_sweep(timeout)
    report = None
    if status == "ok":
        report = parse_report(output)
        if report is None:
            status = "invalid_json"
    summary, emergency, failed = summarise(status, code, report)
    result, text = fit(summary, emergency, limit)
    sys.stdout.buffer.write(text)
    sys.stdout.buffer.flush()
    incomplete = code or result["hook_status"] != "ok" or failed or result.get("critical_overflow")
    return 1 if STRICT and incomplete else 0


sys.exit(main())
' "$0" "$@"
