"""Real running spans of the configured cloud VM from Google's own instance events. hours.py [--guard] [--config PATH] [--state-dir PATH]
--guard: exit 75 with one sentence when the day (KST) or the month passed its limit in the config. A reading is kept 5 minutes."""
import argparse
import datetime as dt
import json
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import query

KST = dt.timezone(dt.timedelta(hours=9))
DEFAULT_CLOUD_USAGE = "/var/lib/agent-platform/cloud-usage.json"


def vm_describe(vm):
    """One describe call returning (status, last start or None, last stop or None). Empty status means unreadable."""
    try:
        r = subprocess.run(
            [
                "gcloud", "compute", "instances", "describe",
                vm["name"], f"--zone={vm['zone']}",
                "--format=json(status,lastStartTimestamp,lastStopTimestamp)",
            ],
            capture_output=True, text=True, timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        query.say(f"vm describe error: {exc}", file=sys.stderr)
        return "", None, None
    if r.returncode != 0:
        msg = (r.stderr or r.stdout).strip().replace("\n", " ")[:200]
        query.say(f"vm describe failed (exit {r.returncode}): {msg}", file=sys.stderr)
        return "", None, None
    try:
        data = json.loads(r.stdout or "{}")
        if not isinstance(data, dict):
            raise ValueError("describe JSON is not an object")
    except (ValueError, TypeError) as exc:
        query.say(f"vm describe parse error: {exc}", file=sys.stderr)
        return "", None, None

    def at(key):
        try:
            return dt.datetime.fromisoformat(str(data.get(key) or "").strip().replace("Z", "+00:00")).timestamp()
        except ValueError:
            return None

    return str(data.get("status") or "").strip(), at("lastStartTimestamp"), at("lastStopTimestamp")


def effective_spans(vm, sp, now=None):
    """sp held against what Google says of the VM now (one describe), since Google can send an operation type that spans() does not know.
    Only TERMINATED ends a run. Any other status, or none that can be read, goes on counting: an open run stays open, and without one
    a run is open from max(lastStartTimestamp, last known end).
    TERMINATED ends an open run at lastStopTimestamp, Google's own time of the stop. The end of an operation of unknown type is not
    taken: it may be no stop, and the hours after it would be lost. Without a stop at or after the last start, all until now counts.
    TERMINATED also adds the last run when it began after all runs known here: its start was of an unknown type."""
    if sp is None:
        return None
    cur = time.time() if now is None else now
    status, last_start, last_stop = vm_describe(vm)
    closed_ends = [e for _, e in sp if e is not None]
    if len(closed_ends) < len(sp):
        if status != "TERMINATED":
            return sp
        query.say("cloud hours: the VM is TERMINATED but no known stop ends its run: an operation type is missing in spans()", file=sys.stderr)
        begin = max(s for s, e in sp if e is None)
        end = last_stop if last_stop is not None and last_stop >= max(begin, last_start or begin) else cur
        return [[s, end if e is None else e] for s, e in sp]
    if status == "TERMINATED":
        if last_start is not None and last_stop is not None and max(closed_ends, default=0.0) < last_start < last_stop:
            return list(sp) + [[last_start, last_stop]]
        return sp
    anchors = [x for x in (last_start, max(closed_ends) if closed_ends else None) if x is not None]
    start = min(max(anchors), cur) if anchors else 0.0
    return list(sp) + [[start, None]]


def spans(vm_name, state_dir, allow_fail=False):
    """[(start, end or None)] in seconds, oldest first.
    When Google cannot be read and no reading of the last hour is kept: returns None if allow_fail, else exits 1."""
    cache = os.path.join(state_dir, "events.json")
    try:
        if time.time() - os.path.getmtime(cache) < 300:
            with open(cache, encoding="utf-8") as fh:
                return json.load(fh)
    except (OSError, ValueError):
        pass
    try:
        r = subprocess.run(
            [
                "gcloud", "compute", "operations", "list",
                f"--filter=targetLink~instances/{vm_name} AND status=DONE",
                "--format=json(operationType,insertTime,endTime,error)",
                "--sort-by=insertTime",
            ],
            capture_output=True, text=True, timeout=60,
        )
    except (OSError, subprocess.TimeoutExpired) as exc:
        try:
            if os.path.exists(cache) and time.time() - os.path.getmtime(cache) < 3600:
                with open(cache, encoding="utf-8") as fh:
                    return json.load(fh)
        except (OSError, ValueError, TypeError):
            pass
        if allow_fail:
            return None
        sys.exit(f"cloud hours: Google's events cannot be read: {exc}")
    if r.returncode:
        try:
            if os.path.exists(cache) and time.time() - os.path.getmtime(cache) < 3600:
                with open(cache, encoding="utf-8") as fh:
                    return json.load(fh)
        except (OSError, ValueError, TypeError):
            pass
        if allow_fail:
            return None
        sys.exit("cloud hours: Google's events cannot be read: " + r.stderr.strip()[:160])
    out, begin = [], None
    try:
        raw_ops = json.loads(r.stdout or "[]")
        if not isinstance(raw_ops, list):
            raise ValueError("events JSON is not a list")
        ops = [
            (o, dt.datetime.fromisoformat(o.get("endTime") or o["insertTime"]).timestamp(), o["operationType"])
            for o in raw_ops
        ]
    except (ValueError, KeyError, TypeError, AttributeError) as exc:
        if allow_fail:
            return None
        sys.exit(f"cloud hours: Google's events cannot be parsed: {exc}")
    for o, t, op_type in ops:
        kind = op_type.split(".")[-1]
        if o.get("error"):
            continue
        if kind in ("start", "insert", "resume", "automaticRestart") and begin is None:
            begin = t
        elif kind in ("stop", "deferredStop", "guestTerminate", "preempted", "suspend", "hostError", "delete") and begin is not None:
            out.append([begin, t])
            begin = None
    if begin is not None:
        out.append([begin, None])
    usage_path = os.environ.get("AP_CLOUD_USAGE_PATH") or DEFAULT_CLOUD_USAGE
    try:  # Google keeps about 14 days of events: older spans come from ap's own record of the VM
        first = out[0][0] if out else time.time()
        with open(usage_path, encoding="utf-8") as fh:
            old_map = json.load(fh)["spans"]
        old = [[dt.datetime.fromisoformat(a).timestamp(), dt.datetime.fromisoformat(b).timestamp()] for a, b in old_map.items()]
        out = sorted(x for x in old if x[1] < first) + out
    except (OSError, ValueError, KeyError, TypeError, AttributeError):
        pass
    try:
        query.atomic_write_json(cache, out)
    except OSError as exc:  # the cache only saves a call
        query.say(f"cloud hours: cache not written: {exc}", file=sys.stderr)
    return out


def seconds(sp, a, b, now=None):
    cur = time.time() if now is None else now
    return sum(max(0, min(e or cur, b) - max(s, a)) for s, e in sp)


def day_start(now=None):
    n = dt.datetime.fromtimestamp(now or time.time(), KST)
    return n.replace(hour=0, minute=0, second=0, microsecond=0).timestamp()


def month_start(now=None):
    n = dt.datetime.fromtimestamp(now or time.time(), KST)
    return n.replace(day=1, hour=0, minute=0, second=0, microsecond=0).timestamp()


def main(argv=None):
    ap = argparse.ArgumentParser(description="Running hours of the configured cloud VM.")
    ap.add_argument("--guard", action="store_true")
    ap.add_argument("--config", default=None)
    ap.add_argument("--state-dir", default=None)
    args = ap.parse_args(argv)
    try:
        cfg = query.load_config(args.config)
    except RuntimeError as exc:
        sys.exit(str(exc))
    state_dir = query.state_dir_path(args.state_dir)
    vm = cfg["vm"]
    now = time.time()
    sp = effective_spans(vm, spans(vm["name"], state_dir), now=now)
    d = seconds(sp, day_start(now), now, now=now) / 3600
    m = seconds(sp, month_start(now), now, now=now) / 3600
    if args.guard:
        if d >= vm["day_hours"]:
            query.say(f"cloud limit: {d:.1f} of {vm['day_hours']} hours of today are used", file=sys.stderr)
            return 75
        if m >= vm["month_hours"]:
            query.say(f"cloud limit: {m:.1f} of {vm['month_hours']} hours of this month are used", file=sys.stderr)
            return 75
    else:
        query.say(json.dumps({"day_hours": round(d, 2), "month_hours": round(m, 2), "spans": len(sp), "running": bool(sp and sp[-1][1] is None)}))
    return 0


if __name__ == "__main__":
    sys.exit(main())
