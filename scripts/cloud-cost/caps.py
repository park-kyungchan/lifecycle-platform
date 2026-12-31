"""Google's own spend caps, so that a runaway use stops at Google even when this server is down (the owner, 2026-12-27 13:12Z,
act-rq-466c26bcf23bbf29f875c369ea89c300: nothing may be billed beyond the credit).
caps.py [--dry] [--config PATH] [--state-dir PATH]; the hourly timer runs it after watch.py.
A cap is a monthly GROSS amount for one service of one project, so for Vertex it is what this month has cost so far plus what the
credits still hold, less a reserve for the VM, the disks and late bills. Not covered by Google: VM and disks.
Exception: in the last 3 hours of the last day in Los Angeles (hour >= 21), the dynamic cap drops to left - reserve (without current-month gross) so the new month does not inherit the prior month's gross cap; in those hours Vertex may pause although credit is left, and Google lifts it at the change of month."""
import argparse
import calendar
import datetime as dt
import json
import os
import subprocess
import sys
import urllib.error
import urllib.request
import zoneinfo

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import query

HERE = os.path.dirname(os.path.abspath(__file__))
API = "https://billingbudgets.googleapis.com/v1/"


def g(*a):
    return subprocess.run(["gcloud", *a], capture_output=True, text=True, timeout=60, check=True).stdout.strip()


_NO_REDIRECT = type("_NoRedirect", (urllib.request.HTTPRedirectHandler,), dict.fromkeys(("redirect_request", *(f"http_error_{c}" for c in (301, 302, 303, 307, 308))), lambda *a: None))


def call(method, path, token, main_project, body=None):
    r = urllib.request.Request(
        API + path,
        method=method,
        data=json.dumps(body).encode() if body else None,
        headers={"Authorization": "Bearer " + token, "x-goog-user-project": main_project, "Content-Type": "application/json"},
    )
    try:
        with urllib.request.build_opener(_NO_REDIRECT).open(r, timeout=40) as resp:
            return json.load(resp)
    except urllib.error.HTTPError as e:
        raise RuntimeError("%s %s: %s" % (method, e.code, e.read().decode()[:400]))


def in_month_end_window(now):
    return now.day == calendar.monthrange(now.year, now.month)[1] and now.hour >= 21


def cap_amount(now, gross, unbilled, left, reserve):
    room = max(0.0, float(left) - float(reserve))
    if in_month_end_window(now):
        return room
    return max(0.0, float(gross) + (0.0 if now.day <= 2 else float(unbilled)) + float(left) - float(reserve))


def main(argv=None, now=None):
    ap = argparse.ArgumentParser(description="Maintain Google Cloud monthly gross spend caps.")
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

    main_project = cfg["main_project"]
    reserve = float(cfg["reserve_krw"])
    vertex_service_id = cfg["vertex_service_id"]
    env = dict(os.environ)
    env["AP_CLOUD_COST_CONFIG"] = cfg_p
    env["AP_CLOUD_COST_STATE_DIR"] = state_dir
    r = subprocess.run(
        [sys.executable, "-I", "-B", os.path.join(HERE, "watch.py"), "--dry", "--config", cfg_p, "--state-dir", state_dir],
        capture_output=True, text=True, timeout=120, env=env,
    )
    if r.returncode:
        sys.exit("caps: watch.py failed, the caps stay as they are: " + (r.stderr or r.stdout)[-300:])
    state = json.loads(r.stdout)
    left = state["until_90_krw"] + state["credit_krw"] * 0.1  # already less what is not billed yet
    now = now or dt.datetime.now(zoneinfo.ZoneInfo("America/Los_Angeles"))
    ym = now.strftime("%Y%m")
    gross_rows = query.run(
        f"SELECT IFNULL(SUM(cost),0) c FROM {{t}} WHERE service.id='{vertex_service_id}' "
        f"AND invoice.month='{ym}'"
    )
    if not gross_rows or gross_rows[0].get("c") is None:
        sys.exit("caps: empty gross billing response, the caps stay as they are")
    gross = float(gross_rows[0]["c"])
    in_window = in_month_end_window(now)
    amount = cap_amount(now, gross, state["vertex_unbilled"], left, reserve)

    want = {}
    for entry in cfg["caps"]:
        name = entry["name"]
        project = entry["project"]
        service = entry["service_id"]
        if entry["mode"] == "dynamic":
            min_krw = float(entry.get("min_krw", 1000))
            units = int(max(min_krw, amount) // 1000 * 1000)
        elif entry["mode"] == "fixed":
            units = int(entry["fixed_krw"])
        else:
            sys.exit(f"caps: unknown mode for {name}: {entry['mode']}")
        want[name] = (project, service, units, entry["mode"])

    print(json.dumps({"left_krw": round(left), "vertex_gross_month": round(gross), "caps": {k: v[2] for k, v in want.items()}}))
    if args.dry:
        return 0

    token = g("auth", "print-access-token")
    account = g("billing", "projects", "describe", main_project, "--format=value(billingAccountName)")
    have = {b["displayName"]: b for b in call("GET", account + "/budgets?pageSize=100", token, main_project).get("budgets", [])}
    number = {p: g("projects", "describe", p, "--format=value(projectNumber)") for p in {v[0] for v in want.values()}}
    bad = 0
    for name, (project, service, units, mode) in want.items():
        b = have.get(name)
        try:
            if b:
                f = b.get("budgetFilter", {})
                c = b.get("spendCap") or {}
                if f.get("projects") != ["projects/" + number[project]] or f.get("services") != ["services/" + service] or f.get("calendarPeriod") != "MONTH" or c.get("outputState") not in ("CONFIGURED", "ENFORCED"):
                    print(name, "WRONG: this budget caps nothing or something else", json.dumps(b)[:600])
                    bad = 1
                    continue
                if c.get("outputState") == "ENFORCED":
                    if mode == "dynamic" and not in_window and left > reserve:
                        print(name, "WRONG: dynamic cap ENFORCED while credit exceeds reserve")
                        bad = 1
                    elif mode == "dynamic" and in_window:
                        print(name, "ENFORCED: expected in month-end window; Google lifts it at month change")
                    elif mode == "dynamic":
                        print(name, "ENFORCED: expected with credit left <= reserve")
                    else:
                        print(name, "ENFORCED: Google has paused the service")
                    continue
                if int(b["amount"]["specifiedAmount"].get("units", 0)) == units:
                    print(name, "unchanged", units)
                    continue
                a = call(
                    "PATCH", b["name"] + "?updateMask=amount,spendCap.inputState", token, main_project,
                    {"name": b["name"], "etag": b["etag"], "spendCap": {"inputState": "CONFIGURED"}, "amount": {"specifiedAmount": {"currencyCode": "KRW", "units": str(units)}}},
                )
            else:
                a = call(
                    "POST", account + "/budgets", token, main_project,
                    {
                        "displayName": name,
                        "budgetFilter": {"projects": ["projects/" + project], "services": ["services/" + service], "creditTypesTreatment": "EXCLUDE_ALL_CREDITS", "calendarPeriod": "MONTH"},
                        "amount": {"specifiedAmount": {"units": str(units)}},
                        "thresholdRules": [{"thresholdPercent": t} for t in (0.5, 0.8, 1.0)],
                        "notificationsRule": {"enableProjectLevelRecipients": True},
                        "spendCap": {"inputState": "CONFIGURED"},
                    },
                )
            print(name, a["amount"]["specifiedAmount"], a.get("spendCap"))
        except (RuntimeError, OSError) as e:
            print(name, "FAILED", e)
            bad = 1
    return bad


if __name__ == "__main__":
    sys.exit(main())
