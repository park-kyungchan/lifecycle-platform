"""Hourly: closes the gate when about 90 per cent of the Google credits are used (the owner, 2026-12-25 11:25Z),
and again at 98 per cent (stopping the VM first) or when Google bills money that no credit covers;
it stays closed until he types his confirmation (gate.py open).
watch.py [--dry] [--config PATH] [--state-dir PATH]"""
import argparse
import datetime as dt
import fcntl
import json
import math
import os
import subprocess
import sys
import time

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import hours
import ledger
import query

NS = {"instance": "vps://palantirkc", "account": "root"}
HERE = os.path.dirname(os.path.abspath(__file__))


def parse_ts(s):
    return dt.datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp()


def read_state(path):
    try:
        with open(path, encoding="utf-8") as fh:
            data = json.load(fh)
        if isinstance(data, dict):
            data.setdefault("passed", [])
            return data
    except (OSError, ValueError):
        pass
    return {"passed": []}


def read_vertex_unbilled(cfg, through, now):
    try:
        with open(cfg["vertex_ledger"], encoding="utf-8", errors="replace") as lf:
            micros, unread, unpriced = ledger.open_micros(lf, through - 86400, now)
        return micros / 1e6 * float(cfg["krw_per_usd"]), unread, unpriced
    except OSError as exc:
        query.say(f"vertex ledger unreadable: {exc}", file=sys.stderr)
        return 0.0, -1, 0


def vm_cmd(vm, *args, timeout=180):
    return subprocess.run(
        ["gcloud", "compute", "instances", *args, vm["name"], f"--zone={vm['zone']}"],
        capture_output=True, text=True, timeout=timeout,
    )


def vm_stop(vm):
    try:
        r = vm_cmd(vm, "stop", "--quiet", timeout=180)
        if r.returncode != 0:
            msg = (r.stderr or r.stdout).strip().replace("\n", " ")[:240]
            query.say(f"vm stop failed (exit {r.returncode}): {msg}")
    except (OSError, subprocess.TimeoutExpired) as exc:
        query.say(f"vm stop error: {exc}")


def vm_status(vm):
    return hours.vm_describe(vm)[0]


def vm_seconds(vm, state_dir, through, now):
    sp = hours.spans(vm["name"], state_dir, allow_fail=True)
    if sp is None:
        return max(0.0, now - through)
    return hours.seconds(hours.effective_spans(vm, sp, now=now), through, now, now=now)


def gate_close(cfg_path, state_dir):
    gate_py = os.path.join(HERE, "gate.py")
    timeout = int(os.environ.get("AP_CLOUD_COST_GATE_TIMEOUT", "240"))
    env = dict(os.environ)
    env["AP_CLOUD_COST_CONFIG"] = cfg_path
    env["AP_CLOUD_COST_STATE_DIR"] = state_dir
    try:
        r = subprocess.run(
            [sys.executable, "-I", "-B", gate_py, "close"],
            capture_output=True, text=True, timeout=timeout, env=env,
        )
        query.say(r.stdout + r.stderr, end="")
        return r.returncode == 0
    except subprocess.TimeoutExpired:
        query.say(f"gate: close timed out after {timeout}s")
        return False
    except OSError as exc:
        query.say(f"gate: close error: {exc}")
        return False


def open_disk_finding(disk_day, disk_krw_per_day, used_pct, expires_iso):
    key = f"cloud-cost-disks-{disk_day}"
    body = {
        "action_type": "open_finding",
        "agent": "ap-cloud-cost",
        "session": "ap-cloud-cost",
        "role": "watch",
        "request_id": f"cloud-cost-disk-day-{disk_day}",
        "parameters": {
            "finding": {"object_type": "finding", "namespace": NS, "native_key": key},
            "kind": "incident",
            "detector": "ap-cloud-cost",
            "severity": "urgent",
            "summary": f"Cloud VM disks begin costing ~{round(disk_krw_per_day)} KRW/day on {disk_day} UTC (used {used_pct:.1f}%, credit expires {expires_iso}).",
            "subject": {"object_type": "host", "namespace": NS, "native_key": "cloud"},
        },
    }
    env = {k: v for k, v in os.environ.items() if k not in ("ONT_ROLE", "ONT_AGENT")}
    try:
        r = subprocess.run(["ont", "action", "apply"], input=json.dumps(body), capture_output=True, text=True, timeout=60, env=env)
        text = r.stdout or r.stderr
        try:
            d = json.loads(r.stdout or "{}")
        except ValueError:
            d = {}
        if r.returncode == 0 and d.get("status") == "ok":
            return True
        if d.get("code") in ("request_id_reused", "revision_conflict"):
            return True
        query.say(f"disk finding refused: {text[:300]}")
        return False
    except (OSError, subprocess.TimeoutExpired) as exc:
        query.say(f"disk finding error: {exc}")
        return False


def vm_hour_krw(vm):
    """One hour of the running VM. Google bills Cloud NAT (address and gateway) only while a VM behind it runs, so the config's
    rate for a whole day is booked by the hour."""
    return float(vm["krw_per_hour"]) + float(vm.get("nat_krw_per_day", 0)) / 24.0


def compute_live(cfg, state_dir, now, prev=None):
    rows = query.run(
        "SELECT -SUM((SELECT IFNULL(SUM(c.amount),0) FROM UNNEST(credits) c WHERE c.id LIKE 'FreeTrial%')) trial, "
        "-SUM((SELECT IFNULL(SUM(c.amount),0) FROM UNNEST(credits) c WHERE c.type='PROMOTION' AND c.id NOT LIKE 'FreeTrial%')) monthly, "
        "SUM(cost)+SUM((SELECT IFNULL(SUM(c.amount),0) FROM UNNEST(credits) c)) net, "
        "UNIX_SECONDS(MAX(usage_end_time)) through, "
        "SUM(CASE WHEN usage_start_time >= TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 3 DAY) "
        "AND sku.description LIKE '%PD Capacity%' "
        "THEN cost ELSE 0 END) / GREATEST(1.0, TIMESTAMP_DIFF(MAX(usage_end_time), TIMESTAMP_SUB(CURRENT_TIMESTAMP(), INTERVAL 3 DAY), SECOND) / 86400.0) AS fixed_daily_krw "
        "FROM {t}"
    )
    if not rows or rows[0].get("through") is None:
        raise RuntimeError("empty billing export (no usage_end_time)")
    row = rows[0]
    through = int(float(row["through"]))
    if through <= 0:
        raise RuntimeError(f"invalid billing export usage_end_time: {through}")
    credits = cfg["credits"]
    prev_used = prev.get("used_by_credit") if isinstance(prev, dict) and isinstance(prev.get("used_by_credit"), dict) else {}
    used_by_credit = {}
    for k, c in credits.items():
        orig = float(c["original_krw"])
        tol = max(1000.0, 0.02 * orig)
        prev_u = prev_used.get(k)
        if prev_u is None and k == "trial" and isinstance(prev, dict) and prev.get("size") == orig and prev.get("left_billed") is not None:
            prev_u = max(0.0, orig - float(prev["left_billed"]))
        raw_v = row.get(k)
        if raw_v is None and ((prev_u is not None and float(prev_u) > 0) or k == "trial"):
            raise RuntimeError(f"billed credit '{k}' is NULL: export incomplete")
        used_c = float(raw_v or 0.0)
        if prev_u is not None and used_c < float(prev_u) - tol:
            raise RuntimeError(f"billed credit '{k}' use fell from {float(prev_u):.0f} to {used_c:.0f} KRW: export incomplete")
        used_by_credit[k] = used_c
    use_monthly = "monthly" in credits and used_by_credit.get("monthly", 0.0) > 0
    active_keys = ("trial", "monthly") if use_monthly else ("trial",)
    size, left = 0.0, 0.0
    exp_times, live_exp_times, credits_state, live_credits = [], [], {}, []
    for k in active_keys:
        c = credits[k]
        orig = float(c["original_krw"])
        used_c = used_by_credit[k]
        have = max(0.0, orig - used_c)
        exp_ts = parse_ts(c["expires_at"])
        exp_times.append((exp_ts, c["expires_at"]))
        credits_state[k] = {"left": have, "original": orig, "expires_ts": exp_ts}
        if exp_ts < now + 86400:
            have = 0.0
        else:
            size += orig
            live_exp_times.append((exp_ts, c["expires_at"]))
            live_credits.append(k)
        left += have
    vm = cfg["vm"]
    vm_krw = vm_seconds(vm, state_dir, through, now) / 3600.0 * vm_hour_krw(vm)
    billed_fixed = float(row.get("fixed_daily_krw") or 0.0)
    fixed_daily = max(float(vm["disk_krw_per_day"]), billed_fixed)
    fixed_krw = max(0.0, now - through) / 86400.0 * fixed_daily
    vertex_krw, unread, unpriced = read_vertex_unbilled(cfg, through, now)
    left_now = left - vm_krw - fixed_krw - vertex_krw
    used = (1.0 - left_now / size) if size > 0 else 1.0
    net = float(row.get("net") or 0)
    earliest_exp, earliest_iso = min(live_exp_times or exp_times, key=lambda x: x[0])
    last_good = {
        "at_ts": now,
        "through": through,
        "left_billed": left,
        "size": size,
        "net": net,
        "earliest_expires_ts": earliest_exp,
        "earliest_expires_iso": earliest_iso,
        "fixed_daily_krw": fixed_daily,
        "used_by_credit": used_by_credit,
        "credits": credits_state,
    }
    return {
        "size": size,
        "left_billed": left,
        "left_now": left_now,
        "vm_krw": vm_krw,
        "fixed_krw": fixed_krw,
        "fixed_daily_krw": fixed_daily,
        "vertex_krw": vertex_krw,
        "used": used,
        "net": net,
        "unread": unread,
        "unpriced": unpriced,
        "earliest_exp": earliest_exp,
        "earliest_iso": earliest_iso,
        "live_credits": sorted(live_credits),
        "last_good": last_good,
        "projected": False,
        "billing_error": None,
    }


def _projected_credits(lg, now, earliest_exp):
    raw = lg.get("credits")
    if isinstance(raw, dict) and raw:
        ok = all(
            isinstance(e, dict)
            and all(isinstance(e.get(f), (int, float)) and not isinstance(e.get(f), bool) and math.isfinite(e[f]) for f in ("left", "expires_ts"))
            for e in raw.values()
        )
        if ok:
            live_items = [(k, e) for k, e in raw.items() if float(e["expires_ts"]) >= now + 86400]
            live = [e for _, e in live_items]
            left_b = sum(max(0.0, float(e["left"])) for e in live)
            has_orig = all(isinstance(e.get("original"), (int, float)) and not isinstance(e.get("original"), bool) and math.isfinite(e["original"]) for e in live)
            size_b = sum(max(0.0, float(e["original"])) for e in live) if (live and has_orig) else (0.0 if not live else float(lg["size"]))
            eff_exp = min(float(e["expires_ts"]) for e in live) if live else earliest_exp
            return left_b, size_b, eff_exp, sorted(k for k, _ in live_items)
    return (0.0, 0.0, earliest_exp, []) if earliest_exp < now + 86400 else (float(lg["left_billed"]), float(lg["size"]), earliest_exp, None)


def compute_projected(cfg, state, state_dir, now, err):
    lg = state.get("last_good")
    if not isinstance(lg, dict):
        return None
    if any(lg.get(k) is None for k in ("size", "through", "left_billed", "earliest_expires_ts")):
        return None
    if float(lg["size"]) < 0:
        return None
    vm = cfg["vm"]
    through = float(lg["through"])
    earliest_exp = float(lg["earliest_expires_ts"])
    earliest_iso = lg.get("earliest_expires_iso") or dt.datetime.fromtimestamp(earliest_exp, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    left_billed, size, eff_exp, live_credits = _projected_credits(lg, now, earliest_exp)
    if eff_exp != earliest_exp:
        earliest_exp = eff_exp
        earliest_iso = dt.datetime.fromtimestamp(eff_exp, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
    elapsed = max(0.0, now - through)
    vm_krw = vm_seconds(vm, state_dir, through, now) / 3600.0 * vm_hour_krw(vm)
    fixed_daily = max(float(vm["disk_krw_per_day"]), float(lg.get("fixed_daily_krw") or 0.0))
    fixed_krw = elapsed / 86400.0 * fixed_daily
    vertex_krw, unread, unpriced = read_vertex_unbilled(cfg, through, now)
    left_now = left_billed - vm_krw - fixed_krw - vertex_krw
    used = (1.0 - left_now / size) if size > 0 else 1.0
    net = float(lg.get("net") or 0)
    return {
        "size": size,
        "left_billed": left_billed,
        "left_now": left_now,
        "vm_krw": vm_krw,
        "fixed_krw": fixed_krw,
        "fixed_daily_krw": fixed_daily,
        "vertex_krw": vertex_krw,
        "used": used,
        "net": net,
        "unread": unread,
        "unpriced": unpriced,
        "earliest_exp": earliest_exp,
        "earliest_iso": earliest_iso,
        "live_credits": live_credits,
        "last_good": lg,
        "projected": True,
        "billing_error": str(err)[:200],
    }


def main(argv=None):
    ap = argparse.ArgumentParser(description="Hourly cloud credit watch.")
    ap.add_argument("--dry", action="store_true")
    ap.add_argument("--config", default=None)
    ap.add_argument("--state-dir", default=None)
    args = ap.parse_args(argv)
    cfg_p = query.config_path(args.config)
    state_dir = query.state_dir_path(args.state_dir)
    try:
        cfg = query.load_config(cfg_p)
    except RuntimeError as exc:
        sys.exit(str(exc))
    now = time.time()
    state_file = os.path.join(state_dir, "watch-state.json")
    lock_fh = None
    lock_ok = True
    if not args.dry:
        try:
            os.makedirs(state_dir, exist_ok=True)
            lock_fh = open(os.path.join(state_dir, "watch.lock"), "a+", encoding="utf-8")
            fcntl.flock(lock_fh.fileno(), fcntl.LOCK_EX)
        except OSError as exc:
            lock_ok = False
            if lock_fh is not None:
                lock_fh.close()
                lock_fh = None
            query.say(f"watch: lock unavailable: {exc}", file=sys.stderr)
    try:
        return _run(args, cfg, cfg_p, state_dir, state_file, now, lock_ok=lock_ok)
    finally:
        if lock_fh is not None:
            lock_fh.close()


def _run(args, cfg, cfg_p, state_dir, state_file, now, lock_ok=True):
    state = read_state(state_file)
    try:
        res = compute_live(cfg, state_dir, now, state.get("last_good"))
    except Exception as exc:
        res = compute_projected(cfg, state, state_dir, now, exc)
        if res is None:
            query.say(f"watch: billing read failed and no last_good state exists: {str(exc)[:240]}", file=sys.stderr)
            return 1
    used = res["used"]
    net = res["net"]
    size = res["size"]
    left_now = res["left_now"]
    reserve = float(cfg["reserve_krw"])
    rearmed_90 = False
    cur_live = res["live_credits"]
    if "90" in state.get("passed", []):
        prev_live = state.get("passed_90_credits")
        if prev_live is None:
            lg_credits = (state.get("last_good") or {}).get("credits")
            if isinstance(lg_credits, dict) and lg_credits:
                prev_live = sorted(lg_credits.keys())
        if prev_live is not None and cur_live is not None and cur_live != prev_live:
            state["passed"] = [n for n in state.get("passed", []) if n != "90"]
            state.pop("closing90_at", None)
            state.pop("passed_90_credits", None)
            rearmed_90 = True
    passed_from_opened = False
    try:  # his word given after a closing that failed half way holds for the 90 step
        with open(os.path.join(state_dir, "opened"), encoding="utf-8") as fh:
            if state.get("closing90_at") and int(fh.read().strip()) >= int(state["closing90_at"]) and "90" not in state.get("passed", []):
                state["passed"] = sorted(set(state.get("passed", [])) | {"90"})
                if cur_live is not None:
                    state["passed_90_credits"] = cur_live
                passed_from_opened = True
    except (OSError, ValueError):
        pass
    steps = [
        n for n, on in (
            ("90", used >= 0.90),
            ("100", used >= 0.98),
            ("card", (not res["projected"]) and net > state.get("card_seen", 0) + 100),
        )
        if on and (n != "90" or n not in state.get("passed", []))
    ]
    out = {
        "at": dt.datetime.fromtimestamp(now, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "credit_krw": round(size),
        "until_90_krw": round(left_now - size * 0.1),
        "left_billed": round(res["left_billed"]),
        "not_billed_yet": round(res["vm_krw"] + res["fixed_krw"] + res["vertex_krw"]),
        "fixed_daily_krw": round(res["fixed_daily_krw"]),
        "vertex_unbilled": round(res["vertex_krw"]),
        "used_pct": round(used * 100, 1),
        "card_krw": round(net),
        "closes_now": steps,
        "vertex_batches": (
            f"no new ones: under {round(reserve):,} KRW before 90 per cent"
            if left_now - size * 0.1 < reserve else "allowed"
        ),
        "ledger_unread": res["unread"],
        "ledger_unpriced": res["unpriced"],
    }
    if res["projected"]:
        out["projected"] = True
        out["billing_error"] = res["billing_error"]
    query.say(json.dumps(out))
    if args.dry:
        return 1 if res["projected"] or res["unread"] != 0 else 0

    ok, wrote = True, lock_ok and res["unread"] == 0
    try:  # a full disk must not keep the VM running
        os.makedirs(state_dir, exist_ok=True)
        with open(os.path.join(state_dir, "watch.log"), "a", encoding="utf-8") as fh:
            fh.write(json.dumps(out) + "\n")
        if "90" in steps and not state.get("closing90_at"):
            state["closing90_at"] = int(now)
            query.atomic_write_json(state_file, state)
    except OSError as exc:
        wrote = False
        query.say(f"watch: state not written: {exc}", file=sys.stderr)
    if steps:
        if {"100", "card"} & set(steps):
            # Stop the VM FIRST so a hanging store/gate never leaves compute running.
            vm_stop(cfg["vm"])
            gate_ok = gate_close(cfg_p, state_dir)
            # Re-read VM status after gate close; stop again if it is still not terminated.
            status = vm_status(cfg["vm"])
            if status != "TERMINATED":
                vm_stop(cfg["vm"])
                status = vm_status(cfg["vm"])
            query.say("vm", status or "not read")
            ok = gate_ok and (status == "TERMINATED")
        else:
            ok = gate_close(cfg_p, state_dir)

    finding_ok = True
    fixed_daily = float(res["fixed_daily_krw"])
    if used >= 0.98 or (res["earliest_exp"] - now) <= 14 * 86400:
        disk_day_ts = min(res["earliest_exp"], now + max(0.0, left_now) / fixed_daily * 86400.0)
        disk_day = dt.datetime.fromtimestamp(disk_day_ts, dt.timezone.utc).strftime("%Y-%m-%d")
        finding_ok = open_disk_finding(disk_day, fixed_daily, used * 100.0, res["earliest_iso"])

    state_dirty = passed_from_opened or rearmed_90
    if ok and steps:
        new_passed = sorted(set(state.get("passed", [])) | (set(steps) - {"100", "card"}))
        if new_passed != state.get("passed"):
            state["passed"] = new_passed
            if "90" in steps and cur_live is not None:
                state["passed_90_credits"] = cur_live
            state_dirty = True
    if not res["projected"]:
        state["last_good"] = res["last_good"]
        if ok and "card" in steps:
            state["card_seen"] = max(net, state.get("card_seen", 0))
        state_dirty = True
    if state_dirty:
        try:
            query.atomic_write_json(state_file, state)
        except OSError as exc:
            wrote = False
            query.say(f"watch: state not written: {exc}", file=sys.stderr)
    return (0 if (ok and wrote and finding_ok) else 1) if not res["projected"] else 1


if __name__ == "__main__":
    sys.exit(main())
