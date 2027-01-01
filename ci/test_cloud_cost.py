"""Stand-in tests for scripts/cloud-cost/ (watch.py, caps.py, ledger.py)."""
import contextlib
import datetime as dt
import importlib.machinery
import importlib.util
import io
import json
import os
import stat
import subprocess
import sys
import tempfile
import time
import unittest
import unittest.mock
import zoneinfo
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CC_DIR = ROOT / "scripts" / "cloud-cost"
WATCH_PY = CC_DIR / "watch.py"
CAPS_PY = CC_DIR / "caps.py"


def _load_ledger():
    loader = importlib.machinery.SourceFileLoader("cc_ledger", str(CC_DIR / "ledger.py"))
    spec = importlib.util.spec_from_loader("cc_ledger", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _load_caps():
    loader = importlib.machinery.SourceFileLoader("cc_caps", str(CAPS_PY))
    spec = importlib.util.spec_from_loader("cc_caps", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _load_hours():
    loader = importlib.machinery.SourceFileLoader("cc_hours", str(CC_DIR / "hours.py"))
    spec = importlib.util.spec_from_loader("cc_hours", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _write_exec(path: Path, body: str) -> None:
    path.write_text(body, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)


def _iso(ts: float) -> str:
    return dt.datetime.fromtimestamp(ts, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


class CloudCostWatchTest(unittest.TestCase):
    def _make_env(self, tmp: Path, *, bq_mode: str = "ok", trial_used: float = 100000.0,
                  net: float = 0.0, expires_in_days: float = 60.0, gross: float = 5000.0,
                  fixed_daily_krw: float = 0.0, nat_krw_per_day: float = 0.0,
                  ont_sleep: float = 0.0, gate_timeout: int = 5, vm_status_after_stop: str = "TERMINATED",
                  last_good=None, through_offset_s: float = -3600.0, ledger_lines=()):
        state_dir = tmp / "state"
        state_dir.mkdir(exist_ok=True)
        bin_dir = tmp / "bin"
        bin_dir.mkdir(exist_ok=True)
        ledger_path = tmp / "vertex-ledger.jsonl"
        ledger_path.write_text("\n".join(ledger_lines) + ("\n" if ledger_lines else ""), encoding="utf-8")
        now = time.time()
        through = int(now + through_offset_s)
        cfg = {
            "krw_per_usd": 1500,
            "vm": {
                "name": "test-vm",
                "zone": "test-zone",
                "krw_per_hour": 300,
                "disk_krw_per_day": 700,
                "nat_krw_per_day": nat_krw_per_day,
                "day_hours": 24,
                "month_hours": 744,
            },
            "credits": {
                "trial": {
                    "pool": "gcp-free-trial",
                    "original_krw": 400000,
                    "expires_at": _iso(now + expires_in_days * 86400),
                }
            },
            "reserve_krw": 30000,
            "vertex_ledger": str(ledger_path),
            "main_project": "example-main-proj",
            "vertex_service_id": "C7E2-9256-1C43",
            "caps": [
                {"name": "cap-vertex", "mode": "dynamic", "project": "example-main-proj", "service_id": "C7E2-9256-1C43", "min_krw": 1000},
                {"name": "cap-gemini-api", "mode": "fixed", "project": "example-aux-proj", "service_id": "AEFD-7695-64FA", "fixed_krw": 1000},
            ],
        }
        cfg_path = tmp / "cloud-cost.json"
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")

        if last_good is not None:
            (state_dir / "watch-state.json").write_text(json.dumps({"passed": [], "last_good": last_good}), encoding="utf-8")

        state_store = tmp / "store_state.json"
        state_store.write_text(json.dumps({"holds": [], "floors": {"gcp-free-trial": 10000000}}), encoding="utf-8")

        feed_path = tmp / "fake_feed.py"
        feed_path.write_text(
            f"""
import json, pathlib
DATASET = "billing_export"
RESULT_TABLE = "cloud_report_result"
_STORE = pathlib.Path({str(state_store)!r})
def gcloud(*args):
    if args[:2] == ("config", "get-value"): return "example-main-proj"
    return "fake-token"
def export_table(project, token):
    if {bq_mode!r} == "403":
        raise RuntimeError("HTTP 403 Forbidden: billing export access denied")
    return "gcp_billing_export_v1_FAKE"
def bq(project, token, sql):
    if {bq_mode!r} == "403":
        raise RuntimeError("HTTP 403 Forbidden: billing export access denied")
    if {bq_mode!r} == "empty":
        return []
    if {bq_mode!r} == "null_through":
        return [{{"trial": 0.0, "monthly": 0.0, "net": 0.0, "through": None, "fixed_daily_krw": 0.0}}]
    if "invoice.month" in sql:
        if {bq_mode!r} == "empty_gross":
            return []
        return [{{"c": {gross!r}}}]
    return [{{"trial": {trial_used!r}, "monthly": 0.0, "net": {net!r}, "through": {through!r}, "fixed_daily_krw": {fixed_daily_krw!r}}}]
def store_row(pool):
    st = json.loads(_STORE.read_text(encoding="utf-8"))
    floor = st["floors"].get(pool, 10000000)
    return {{"provider": "gcp", "pool_kind": "credit", "remaining_pct": 50, "remaining_units": "KRW-200000 of 400000", "priority": 1, "notes": "t", "budget_floor_usd_micros": floor}}
def request_of(item):
    return {{"parameters": {{"credit_pool": {{"object_type": "credit_pool", "native_key": item["pool"]}}, **{{k: v for k, v in item.items() if k != "pool"}}}}}}
""",
            encoding="utf-8",
        )

        call_log = tmp / "calls.jsonl"
        vm_state_file = tmp / "vm_state.txt"
        vm_state_file.write_text("RUNNING", encoding="utf-8")
        vm_last_start_file = tmp / "vm_last_start.txt"
        vm_last_stop_file = tmp / "vm_last_stop.txt"
        vm_describe_fail_file = tmp / "vm_describe_fail.txt"
        ops_file = tmp / "ops.json"

        _write_exec(
            bin_dir / "gcloud",
            f"""#!/usr/bin/env python3
import json, pathlib, sys, time
args = sys.argv[1:]
with open({str(call_log)!r}, "a") as fh:
    fh.write(json.dumps({{"t": time.time(), "tool": "gcloud", "args": args}}) + "\\n")
if args[:3] == ["compute", "operations", "list"]:
    p = pathlib.Path({str(ops_file)!r})
    print(p.read_text(encoding="utf-8") if p.exists() else "[]")
elif args[:3] == ["compute", "instances", "stop"]:
    open({str(vm_state_file)!r}, "w").write({vm_status_after_stop!r})
elif args[:3] == ["compute", "instances", "describe"]:
    if pathlib.Path({str(vm_describe_fail_file)!r}).exists():
        print("ERROR: describe failed", file=sys.stderr)
        sys.exit(1)
    st = open({str(vm_state_file)!r}).read().strip()
    if any("json(" in a for a in args):
        obj = {{"status": st}}
        lsp = pathlib.Path({str(vm_last_start_file)!r})
        if lsp.exists():
            ts = lsp.read_text(encoding="utf-8").strip()
            if ts:
                obj["lastStartTimestamp"] = ts
        lep = pathlib.Path({str(vm_last_stop_file)!r})
        if lep.exists():
            obj["lastStopTimestamp"] = lep.read_text(encoding="utf-8").strip()
        print(json.dumps(obj))
    else:
        print(st)
""",
        )

        _write_exec(
            bin_dir / "ont",
            f"""#!/usr/bin/env python3
import json, pathlib, sys, time
_STORE = pathlib.Path({str(state_store)!r})
raw = sys.stdin.read()
body = json.loads(raw) if raw.strip() else {{}}
with open({str(call_log)!r}, "a") as fh:
    fh.write(json.dumps({{"t": time.time(), "tool": "ont", "args": sys.argv[1:], "body": body}}) + "\\n")
if {ont_sleep!r} > 0 and body.get("action_type") in ("set_hold", "upsert_credit_pool"):
    time.sleep({ont_sleep!r})
st = json.loads(_STORE.read_text(encoding="utf-8"))
if sys.argv[1:] == ["search"]:
    if body.get("object_type") == "hold":
        print(json.dumps({{"status": "ok", "result": {{"objects": st["holds"]}}}}))
    else:
        print(json.dumps({{"status": "ok", "result": {{"objects": []}}}}))
elif sys.argv[1:] == ["get"]:
    req_id = body.get("id", {{}})
    if req_id.get("object_type") == "request":
        rk = req_id.get("native_key")
        rprops = st.get("requests", {{}}).get(rk)
        if rprops is None:
            print(json.dumps({{"status": "refused", "code": "object_not_found"}}))
            sys.exit(2)
        fields = {{k: {{"kind": "value", "value": v}} for k, v in rprops.items()}}
        print(json.dumps({{"status": "ok", "result": {{"objects": [{{"head": 1, "observations": [{{"revision": 1, "fields": fields}}]}}]}}}}))
    else:
        print(json.dumps({{"status": "ok", "result": {{"objects": []}}}}))
else:
    at = body.get("action_type")
    params = body.get("parameters", {{}})
    edits = []
    if at == "set_hold":
        hid = {{"object_type": "hold", "native_key": f"hold-{{len(st['holds']) + 1}}"}}
        st["holds"].append({{"id": hid, "effect": params.get("effect")}})
        edits.append({{"id": hid}})
    elif at == "grant_owner_word":
        edits.append({{"id": {{"object_type": "owner_word", "native_key": "ow-1"}}}})
    elif at == "lift_hold":
        target = params.get("hold")
        st["holds"] = [h for h in st["holds"] if h["id"] != target]
    elif at == "upsert_credit_pool":
        nk = params["credit_pool"]["native_key"]
        st["floors"][nk] = params["budget_floor_usd_micros"]
    _STORE.write_text(json.dumps(st), encoding="utf-8")
    print(json.dumps({{"status": "ok", "result": {{"edits": edits}}}}))
""",
        )

        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}",
            "AP_CLOUD_COST_CONFIG": str(cfg_path),
            "AP_CLOUD_COST_STATE_DIR": str(state_dir),
            "AP_CLOUD_USAGE_PATH": str(tmp / "cloud-usage.json"),
            "AP_CREDIT_FEED_PATH": str(feed_path),
            "AP_CLOUD_COST_GATE_TIMEOUT": str(gate_timeout),
        }
        return env, state_dir, call_log, now

    def _read_calls(self, call_log: Path):
        if not call_log.exists():
            return []
        return [json.loads(ln) for ln in call_log.read_text(encoding="utf-8").splitlines() if ln.strip()]

    def test_missing_config_fails_closed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env = {**os.environ, "AP_CLOUD_COST_CONFIG": str(Path(tmp) / "missing.json"), "AP_CLOUD_COST_STATE_DIR": tmp}
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("unreadable", r.stderr)

    def test_live_below_90_zero_ont_calls_and_persists_last_good(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, call_log, _ = self._make_env(Path(tmp), trial_used=200000.0)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["closes_now"], [])
            self.assertEqual(out["credit_krw"], 400000)
            ont_calls = [c for c in self._read_calls(call_log) if c["tool"] == "ont"]
            self.assertEqual(ont_calls, [])
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertIn("last_good", st)
            self.assertEqual(st["last_good"]["size"], 400000.0)
            self.assertTrue((state_dir / "watch.log").is_file())

    def test_vm_stopped_first_even_when_store_hangs(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, _, call_log, _ = self._make_env(
                Path(tmp),
                trial_used=395000.0,  # >= 98%
                ont_sleep=8.0,
                gate_timeout=1,
            )
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1)  # gate timed out
            self.assertIn("timed out", r.stdout)
            self.assertIn("vm TERMINATED", r.stdout)
            calls = self._read_calls(call_log)
            stop_idx = next(i for i, c in enumerate(calls) if c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"])
            ont_idx = next(i for i, c in enumerate(calls) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold")
            describe_after_idx = max(i for i, c in enumerate(calls) if c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "describe"])
            self.assertLess(stop_idx, ont_idx, "VM must be stopped BEFORE gate/ont runs")
            self.assertGreater(describe_after_idx, ont_idx, "VM status must be re-read AFTER gate/ont runs")
            finding_calls = [c for c in calls if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "open_finding"]
            self.assertEqual(len(finding_calls), 1)
            self.assertEqual(finding_calls[0]["body"]["parameters"]["severity"], "urgent")

    def test_403_near_limit_projects_and_closes_and_stops_vm(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 8200.0,  # 97.95%; 1h VM (300) + disk (~29) pushes past 98%
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
            }
            env, state_dir, call_log, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out["projected"])
            self.assertIn("100", out["closes_now"])
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls))
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls))
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "open_finding" for c in calls))
            log_line = json.loads((state_dir / "watch.log").read_text(encoding="utf-8").splitlines()[-1])
            self.assertTrue(log_line["projected"])

    def test_single_403_far_from_limit_does_not_close(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 110000.0,  # ~72.5% used
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
            }
            env, _, call_log, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1)  # still exits 1 to alert watch
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out["projected"])
            self.assertEqual(out["closes_now"], [])
            calls = self._read_calls(call_log)
            self.assertFalse(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls))
            self.assertFalse(any(c["tool"] == "ont" for c in calls))

    def test_projected_90_closing_is_remembered_in_passed(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 40100.0,  # 1h VM (300) + disk (~29) -> ~90.08% used, < 98%
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
            }
            env, state_dir, call_log, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg)
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 1)
            out1 = json.loads(r1.stdout.splitlines()[0])
            self.assertTrue(out1["projected"])
            self.assertEqual(out1["closes_now"], ["90"])
            st1 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertIn("90", st1["passed"])
            self.assertEqual(st1["last_good"], lg)
            set_holds_1 = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(set_holds_1), 1)

            # Next hour under 403 after owner opened gate: "90" must not close again.
            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 1)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertTrue(out2["projected"])
            self.assertEqual(out2["closes_now"], [])
            set_holds_2 = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(set_holds_2), 1)

        # Projected >= 98% ("100") must NOT be remembered in passed and must keep closing.
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg_98 = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 7900.0,  # >= 98% even after r1 stops the VM
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
            }
            env, state_dir, call_log, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg_98)
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 1)
            out1 = json.loads(r1.stdout.splitlines()[0])
            self.assertIn("100", out1["closes_now"])
            st1 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertNotIn("100", st1["passed"])
            self.assertEqual(st1["last_good"], lg_98)
            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 1)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertIn("100", out2["closes_now"])

    def test_expiry_within_14_days_opens_disk_finding(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, _, call_log, now = self._make_env(Path(tmp), trial_used=100000.0, expires_in_days=10.0)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            expected_day = dt.datetime.fromtimestamp(now + 10.0 * 86400, dt.timezone.utc).strftime("%Y-%m-%d")
            findings = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "open_finding"]
            self.assertEqual(len(findings), 1)
            self.assertIn(expected_day, findings[0]["body"]["parameters"]["summary"])
            self.assertEqual(findings[0]["body"]["parameters"]["finding"]["native_key"], f"cloud-cost-disks-{expected_day}")

    def test_caps_dry_uses_config(self) -> None:
        import contextlib
        import io
        la = zoneinfo.ZoneInfo("America/Los_Angeles")
        caps = _load_caps()
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=300000.0, gross=5000.0)
            t0 = dt.datetime.now(la)
            r = subprocess.run([sys.executable, "-I", "-B", str(CAPS_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
            t1 = dt.datetime.now(la)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout)
            self.assertEqual(out["caps"]["cap-gemini-api"], 1000)
            self.assertEqual(out["caps"]["cap-vertex"] % 1000, 0)
            in0, in1 = caps.in_month_end_window(t0), caps.in_month_end_window(t1)
            if in0 and in1:
                self.assertEqual(out["caps"]["cap-vertex"], 69000)
            elif not in0 and not in1:
                self.assertGreaterEqual(out["caps"]["cap-vertex"], 70000)
            else:
                self.assertIn(out["caps"]["cap-vertex"], range(69000, 75000, 1000))

            saved_env = {k: os.environ.get(k) for k in ("AP_CLOUD_COST_CONFIG", "AP_CLOUD_COST_STATE_DIR", "AP_CREDIT_FEED_PATH", "AP_CLOUD_USAGE_PATH", "PATH")}
            try:
                for k in saved_env:
                    os.environ[k] = env[k]
                buf_before, buf_in = io.StringIO(), io.StringIO()
                with contextlib.redirect_stdout(buf_before):
                    rc_before = caps.main(["--dry", "--config", env["AP_CLOUD_COST_CONFIG"], "--state-dir", str(state_dir)], now=dt.datetime(2026, 12, 31, 20, 59, tzinfo=la))
                with contextlib.redirect_stdout(buf_in):
                    rc_in = caps.main(["--dry", "--config", env["AP_CLOUD_COST_CONFIG"], "--state-dir", str(state_dir)], now=dt.datetime(2026, 12, 31, 21, 0, tzinfo=la))
            finally:
                for k, v in saved_env.items():
                    if v is None:
                        os.environ.pop(k, None)
                    else:
                        os.environ[k] = v
            self.assertEqual(rc_before, 0)
            self.assertGreaterEqual(json.loads(buf_before.getvalue())["caps"]["cap-vertex"], 70000)
            self.assertEqual(rc_in, 0)
            self.assertEqual(json.loads(buf_in.getvalue())["caps"]["cap-vertex"], 69000)

    def test_billed_fixed_daily_in_state_projection_and_finding(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, call_log, _ = self._make_env(
                Path(tmp),
                trial_used=395000.0,  # >= 98%
                fixed_daily_krw=950.0,  # billed > config 700
            )
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["fixed_daily_krw"], 950)
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st["last_good"]["fixed_daily_krw"], 950.0)
            findings = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "open_finding"]
            self.assertEqual(len(findings), 1)
            summary = findings[0]["body"]["parameters"]["summary"]
            self.assertIn("Cloud VM disks begin costing", summary)
            self.assertIn("~950 KRW/day", summary)

    def test_nat_is_booked_by_the_hour_the_vm_runs(self) -> None:
        # The config keeps its rate for a whole day: 240 a day are 10 for each hour that the VM runs, and none for the others.
        for mode in ("ok", "403"):
            for status, vm_krw in (("TERMINATED", 0), ("RUNNING", 48 * (300 + 10))):
                with self.subTest(export=mode, status=status), tempfile.TemporaryDirectory() as tmp:
                    now = time.time()
                    lg = {
                        "at_ts": now - 2 * 86400, "through": now - 2 * 86400, "left_billed": 300000.0, "size": 400000.0, "net": 0.0,
                        "earliest_expires_ts": now + 60 * 86400, "earliest_expires_iso": _iso(now + 60 * 86400), "fixed_daily_krw": 700.0,
                    }
                    env, _, _, _ = self._make_env(Path(tmp), bq_mode=mode, nat_krw_per_day=240.0, last_good=lg, through_offset_s=-2 * 86400)
                    (Path(tmp) / "vm_state.txt").write_text(status, encoding="utf-8")
                    r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
                    out = json.loads(r.stdout.splitlines()[0])
                    self.assertEqual(out["fixed_daily_krw"], 700, out)
                    self.assertAlmostEqual(out["not_billed_yet"], 2 * 700 + vm_krw, delta=5)

    def test_ledger_open_micros_cases(self) -> None:
        led = _load_ledger()
        now = 1_800_000_000
        through = now - 3600
        fresh_at = _iso(now - 60)
        stale_at = _iso(now - 4 * 86400)
        lines = [
            json.dumps({"rid": "a", "event": "reserve", "at": fresh_at, "usd_micros": 100}),
            json.dumps({"rid": "a", "event": "settle", "at": fresh_at, "usd_micros": None}),
            json.dumps({"rid": "b", "event": "release", "at": fresh_at, "usd_micros": 500}),
            json.dumps({"rid": "c", "event": "reserve", "at": stale_at, "usd_micros": 999}),
            "not-json",
        ]
        micros, unread, unpriced = led.open_micros(lines, through, now)
        self.assertEqual(micros, 100)
        self.assertEqual(unread, 1)
        self.assertEqual(unpriced, 0)

    def test_empty_bill_and_null_through_fallback_and_caps_fails_closed(self) -> None:
        # Scenario 1: empty rows / NULL MAX(usage_end_time) fall back to projection without TypeError/IndexError.
        for mode in ("empty", "null_through"):
            with tempfile.TemporaryDirectory() as tmp:
                now = time.time()
                lg = {
                    "at_ts": now - 3600,
                    "through": now - 3600,
                    "left_billed": 200000.0,
                    "size": 400000.0,
                    "net": 0.0,
                    "earliest_expires_ts": now + 60 * 86400,
                    "earliest_expires_iso": _iso(now + 60 * 86400),
                }
                env, _, _, _ = self._make_env(Path(tmp), bq_mode=mode, last_good=lg)
                r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r.returncode, 1)
                self.assertNotIn("Traceback", r.stderr)
                out = json.loads(r.stdout.splitlines()[0])
                self.assertTrue(out["projected"])
                self.assertEqual(out["closes_now"], [])

        # caps.py exits cleanly when gross query returns [].
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(Path(tmp), bq_mode="empty_gross")
            r = subprocess.run([sys.executable, "-I", "-B", str(CAPS_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
            self.assertNotEqual(r.returncode, 0)
            self.assertIn("empty gross billing response", r.stderr)
            self.assertNotIn("Traceback", r.stderr)

    def test_stale_last_good_uses_hours_spans_and_reserve_cutoff(self) -> None:
        # Scenario 2: 7-day-old last_good with VM off in events.json does NOT deduct 7*24h VM spend.
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            through = now - 7 * 86400
            lg = {
                "at_ts": through,
                "through": through,
                "left_billed": 100000.0,  # real used = 75%
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
            }
            # Reserve 4 days ago is newer than through (7d ago) and must be counted.
            res_4d = json.dumps({"rid": "old-open", "event": "reserve", "at": _iso(now - 4 * 86400), "usd_micros": 1_000_000})
            env, state_dir, _, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg, ledger_lines=[res_4d])
            (state_dir / "events.json").write_text(json.dumps([[through - 7200, through - 3600]]), encoding="utf-8")
            (Path(tmp) / "vm_state.txt").write_text("TERMINATED", encoding="utf-8")  # the VM of this case is off
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out["projected"])
            self.assertEqual(out["closes_now"], [])
            # 7d disk (~4900) + 1 USD vertex (1500) = ~6400, NOT +50400 VM.
            self.assertLess(out["not_billed_yet"], 10000)
            self.assertEqual(out["vertex_unbilled"], 1500)

    def test_caps_month_boundary_query_uses_single_la_snapshot(self) -> None:
        # Scenario 3: caps.py queries invoice.month with an explicit YYYYMM from its LA datetime snapshot.
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(Path(tmp), trial_used=300000.0, gross=5000.0)
            sql_log = Path(tmp) / "sql.log"
            feed_path = Path(env["AP_CREDIT_FEED_PATH"])
            orig = feed_path.read_text(encoding="utf-8")
            feed_path.write_text(
                orig.replace(
                    'if "invoice.month" in sql:',
                    f'if "invoice.month" in sql:\n        open({str(sql_log)!r}, "a").write(sql + "\\n")',
                ),
                encoding="utf-8",
            )
            r = subprocess.run([sys.executable, "-I", "-B", str(CAPS_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            q = sql_log.read_text(encoding="utf-8")
            self.assertNotIn("CURRENT_DATE('America/Los_Angeles')", q)
            self.assertRegex(q, r"invoice\.month='\d{6}'")

    def test_concurrent_watch_and_gate_serialized_by_flock(self) -> None:
        # Scenario 4: two concurrent watch.py runs do not lose passed; two gate.py close runs create 1 hold.
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, call_log, _ = self._make_env(Path(tmp), trial_used=365000.0)  # >90%, <98%
            p1 = subprocess.Popen([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            p2 = subprocess.Popen([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            o1, e1 = p1.communicate(timeout=20)
            o2, e2 = p2.communicate(timeout=20)
            self.assertEqual(p1.returncode, 0, o1 + e1)
            self.assertEqual(p2.returncode, 0, o2 + e2)
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertIn("90", st["passed"])
            set_holds = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(set_holds), 1)
            store = json.loads((Path(tmp) / "store_state.json").read_text(encoding="utf-8"))
            self.assertEqual(len(store["holds"]), 1)

    def test_gate_open_status_and_half_closed_detection(self) -> None:
        # Scenario 5: status detects hold=None + floor=SHUT as "half closed" (not "open"); open lifts all holds.
        gate_py = CC_DIR / "gate.py"
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=365000.0)
            store_path = Path(tmp) / "store_state.json"
            store_path.write_text(json.dumps({"holds": [], "floors": {"gcp-free-trial": 1_000_000_000}}), encoding="utf-8")
            rs = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "status"], env=env, capture_output=True, text=True)
            self.assertEqual(rs.returncode, 0)
            self.assertEqual(rs.stdout.strip(), "half closed")

            # Seed 2 holds (simulating legacy duplicate) and confirm gate.py open lifts both and resets floor.
            store_path.write_text(
                json.dumps({
                    "holds": [
                        {"id": {"object_type": "hold", "native_key": "hold-1"}, "effect": "Paid Google use until the owner confirms the cost report"},
                        {"id": {"object_type": "hold", "native_key": "hold-2"}, "effect": "Paid Google use until the owner confirms the cost report"},
                    ],
                    "floors": {"gcp-free-trial": 1_000_000_000},
                }),
                encoding="utf-8",
            )
            ro = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "open", "act-rq-0123456789abcdef0123456789abcdef"], env=env, capture_output=True, text=True)
            self.assertEqual(ro.returncode, 0, ro.stdout + ro.stderr)
            self.assertEqual(ro.stdout.strip(), "open")
            after = json.loads(store_path.read_text(encoding="utf-8"))
            self.assertEqual(after["holds"], [])
            self.assertEqual(after["floors"]["gcp-free-trial"], 10_000_000)
            self.assertTrue((state_dir / "opened").is_file())

            # Short invalid request key refused.
            rb = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "open", "bad"], env=env, capture_output=True, text=True)
            self.assertNotEqual(rb.returncode, 0)

    def test_card_seen_only_bumped_on_card_step(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            # net=90 triggers only "90" (not "card" since 90 <= 0 + 100); card_seen must stay 0.
            env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=365000.0, net=90.0)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st.get("card_seen", 0), 0)

    def test_m1_unwritable_state_files_still_stop_vm_and_exit_1(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, call_log, _ = self._make_env(Path(tmp), trial_used=396000.0)  # 99% used
            # Directories raise IsADirectoryError (OSError) even as root, and propagate into gate.py subprocess.
            for name in ("watch.lock", "watch.log", "events.json", "gate.lock", "watch-state.json"):
                (state_dir / name).mkdir()
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1)
            self.assertNotIn("Traceback", r.stderr)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), calls)

    def test_m2_credit_use_fell_or_null_per_credit_projects_and_blocks_caps(self) -> None:
        # Subtest A: trial credit fell sharply vs last_good -> projected, last_good kept, exit 1, caps fails.
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 150000.0,
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
                "used_by_credit": {"trial": 250000.0},
            }
            env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=50000.0, last_good=lg)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out.get("projected"), out)
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st["last_good"], lg)
            rc = subprocess.run([sys.executable, "-I", "-B", str(CAPS_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
            self.assertNotEqual(rc.returncode, 0, rc.stdout + rc.stderr)

        # Subtest B: trial credit is NULL while last_good had usage.
        with tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 150000.0,
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
                "used_by_credit": {"trial": 250000.0},
            }
            env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=None, last_good=lg)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out.get("projected"), out)
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st["last_good"], lg)

        # Subtest C: monthly credit turns NULL (changing use_monthly & size!) while last_good had monthly usage.
        for monthly_val in (None, 0.0):
            with tempfile.TemporaryDirectory() as tmp:
                now = time.time()
                lg = {
                    "at_ts": now - 3600,
                    "through": now - 3600,
                    "left_billed": 210000.0,
                    "size": 500000.0,
                    "net": 0.0,
                    "earliest_expires_ts": now + 60 * 86400,
                    "earliest_expires_iso": _iso(now + 60 * 86400),
                    "used_by_credit": {"trial": 250000.0, "monthly": 40000.0},
                }
                env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=250000.0, last_good=lg)
                cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
                cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
                cfg["credits"]["monthly"] = {"pool": "gcp-gdp-monthly", "original_krw": 100000, "expires_at": _iso(now + 90 * 86400)}
                cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
                store_path = Path(tmp) / "store_state.json"
                st_data = json.loads(store_path.read_text(encoding="utf-8"))
                st_data["floors"]["gcp-gdp-monthly"] = 10000000
                store_path.write_text(json.dumps(st_data), encoding="utf-8")
                feed_path = Path(env["AP_CREDIT_FEED_PATH"])
                feed_path.write_text(feed_path.read_text(encoding="utf-8").replace('"monthly": 0.0', f'"monthly": {monthly_val!r}'), encoding="utf-8")
                r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
                out = json.loads(r.stdout.splitlines()[0])
                self.assertTrue(out.get("projected"), (monthly_val, out))
                st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
                self.assertEqual(st["last_good"], lg)

    def test_m3_corrupt_events_bad_ledger_byte_and_missing_ledger(self) -> None:
        # Subtest A: broken JSON / missing field in gcloud operations list does not crash watch.py.
        for bad_ops in ("{not-json", json.dumps([{"insertTime": "2026-12-27T00:00:00Z"}])):
            with tempfile.TemporaryDirectory() as tmp:
                env, _, _, _ = self._make_env(Path(tmp), trial_used=100000.0)
                gcloud_bin = Path(env["PATH"].split(":")[0]) / "gcloud"
                gcloud_bin.write_text(gcloud_bin.read_text(encoding="utf-8").replace('print("[]")', f'print({bad_ops!r})'), encoding="utf-8")
                r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
                self.assertNotIn("Traceback", r.stderr)
                out = json.loads(r.stdout.splitlines()[0])
                self.assertFalse(out.get("projected", False))

        # Subtest B: single bad UTF-8 byte on line 2 counts only that line unread; lines 1 & 3 are still summed.
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, now = self._make_env(Path(tmp), trial_used=100000.0)
            cfg = json.loads(Path(env["AP_CLOUD_COST_CONFIG"]).read_text(encoding="utf-8"))
            good1 = json.dumps({"rid": "r1", "event": "reserve", "at": _iso(now - 60), "usd_micros": 1_000_000}).encode()
            bad2 = b'{"rid":"r2","event":"reserve","at":"' + _iso(now - 60).encode() + b'","note":"\xff","usd_micros":5000000}'
            good3 = json.dumps({"rid": "r3", "event": "reserve", "at": _iso(now - 60), "usd_micros": 2_000_000}).encode()
            Path(cfg["vertex_ledger"]).write_bytes(good1 + b"\n" + bad2 + b"\n" + good3 + b"\n")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["ledger_unread"], 1)
            self.assertEqual(out["vertex_unbilled"], 4500)  # (1 + 2) USD * 1500 KRW

        # Subtest C: missing vertex_ledger exits 1 visibly (never exit 0) and blocks caps.py.
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(Path(tmp), trial_used=100000.0)
            cfg = json.loads(Path(env["AP_CLOUD_COST_CONFIG"]).read_text(encoding="utf-8"))
            Path(cfg["vertex_ledger"]).unlink()
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["ledger_unread"], -1)
            self.assertIn("vertex ledger unreadable", r.stderr)
            rc = subprocess.run([sys.executable, "-I", "-B", str(CAPS_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
            self.assertNotEqual(rc.returncode, 0, rc.stdout + rc.stderr)

    def test_m4_half_closed_90_respects_opened_and_retries_without_opened(self) -> None:
        gate_py = CC_DIR / "gate.py"
        # Sequence A: close sets hold then fails upsert_credit_pool; owner opens; next run at 91% does NOT close again.
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, call_log, _ = self._make_env(Path(tmp), trial_used=364000.0)  # 91%
            ont_bin = Path(env["PATH"].split(":")[0]) / "ont"
            orig_ont = ont_bin.read_text(encoding="utf-8")
            fail_flag = Path(tmp) / "fail_upsert"
            fail_flag.write_text("1", encoding="utf-8")
            ont_bin.write_text(
                orig_ont.replace(
                    'elif at == "upsert_credit_pool":',
                    f'elif at == "upsert_credit_pool" and pathlib.Path({str(fail_flag)!r}).exists():\n        print(json.dumps({{"status": "refused"}})); sys.exit(1)\n    elif at == "upsert_credit_pool":',
                ),
                encoding="utf-8",
            )
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 1, r1.stdout + r1.stderr)
            st1 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertTrue(st1.get("closing90_at"), st1)
            self.assertNotIn("90", st1.get("passed", []))

            # Owner opens (after upsert works again).
            fail_flag.unlink()
            ro = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "open", "act-rq-0123456789abcdef0123456789abcdef"], env=env, capture_output=True, text=True)
            self.assertEqual(ro.returncode, 0, ro.stdout + ro.stderr)
            # Ensure opened timestamp >= closing90_at.
            (state_dir / "opened").write_text(str(int(st1["closing90_at"]) + 1), encoding="utf-8")

            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertEqual(out2["closes_now"], [])
            set_holds = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(set_holds), 1)

        # Sequence B: close fails half-way, owner has NOT opened; next run at 91% closes again.
        with tempfile.TemporaryDirectory() as tmp:
            env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=364000.0)
            ont_bin = Path(env["PATH"].split(":")[0]) / "ont"
            orig_ont = ont_bin.read_text(encoding="utf-8")
            fail_flag = Path(tmp) / "fail_upsert"
            fail_flag.write_text("1", encoding="utf-8")
            ont_bin.write_text(
                orig_ont.replace(
                    'elif at == "upsert_credit_pool":',
                    f'elif at == "upsert_credit_pool" and pathlib.Path({str(fail_flag)!r}).exists():\n        print(json.dumps({{"status": "refused"}})); sys.exit(1)\n    elif at == "upsert_credit_pool":',
                ),
                encoding="utf-8",
            )
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 1)
            fail_flag.unlink()
            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertEqual(out2["closes_now"], ["90"])

    def test_m5_live_empty_events_while_vm_running_counts_vm_hours(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(Path(tmp), trial_used=100000.0, through_offset_s=-36000.0)  # 10h ago
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertGreaterEqual(out["not_billed_yet"], 3000)  # 10h * 300 KRW/h

        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(Path(tmp), trial_used=100000.0, through_offset_s=-36000.0)
            (Path(tmp) / "vm_state.txt").write_text("TERMINATED", encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertLess(out["not_billed_yet"], 500)

    def test_m1_devfull_stdout_stderr_and_gate_close_direct(self) -> None:
        # Three cases from devfull.py: stdout/stderr on /dev/full must not block VM stop or hold set.
        for name, target, broken in (
            ("pipe_broken", None, True),
            ("devfull_broken", "/dev/full", True),
            ("devfull_fine", "/dev/full", False),
        ):
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                env, state_dir, call_log, _ = self._make_env(Path(tmp), trial_used=396000.0)  # 99%
                if broken:
                    for n in ("watch.lock", "watch.log", "events.json", "gate.lock", "watch-state.json"):
                        (state_dir / n).mkdir()
                if target:
                    with open(target, "a") as out_fh:
                        r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, stdout=out_fh, stderr=out_fh, timeout=20)
                else:
                    r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, timeout=20)
                calls = self._read_calls(call_log)
                self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), (name, r.returncode))
                self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), (name, r.returncode))
                if broken:
                    self.assertNotEqual(r.returncode, 0, name)
                    self.assertNotEqual(r.returncode, 120, name)
                else:
                    self.assertEqual(r.returncode, 0, name)

        # gate.py close run directly with stdout/stderr on /dev/full.
        gate_py = CC_DIR / "gate.py"
        for lock_broken in (True, False):
            with self.subTest(gate_lock_broken=lock_broken), tempfile.TemporaryDirectory() as tmp:
                env, state_dir, _, _ = self._make_env(Path(tmp), trial_used=396000.0)
                if lock_broken:
                    (state_dir / "gate.lock").mkdir()
                with open("/dev/full", "a") as out_fh:
                    r = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "close"], env=env, stdout=out_fh, stderr=out_fh, timeout=20)
                store = json.loads((Path(tmp) / "store_state.json").read_text(encoding="utf-8"))
                self.assertEqual(len(store["holds"]), 1, (lock_broken, r.returncode))
                self.assertEqual(store["floors"]["gcp-free-trial"], 1_000_000_000, (lock_broken, r.returncode))
                if lock_broken:
                    self.assertNotEqual(r.returncode, 0)
                    self.assertNotEqual(r.returncode, 120)
                else:
                    self.assertEqual(r.returncode, 0)

    def test_n1_vm_seconds_with_old_usage_automatic_restart_and_last_start(self) -> None:
        # (a) Closed old run in cloud-usage.json + empty events + VM RUNNING + bill 3d late -> 100.9% real, stops VM and closes.
        with self.subTest(case="a_live_running_old_usage"), tempfile.TemporaryDirectory() as tmp:
            env, _, call_log, now = self._make_env(Path(tmp), trial_used=379900.0, through_offset_s=-3 * 86400)
            Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                json.dumps({"spans": {_iso(now - 5 * 86400): _iso(now - 4 * 86400)}}), encoding="utf-8",
            )
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertIn("100", out["closes_now"], out)
            self.assertGreaterEqual(out["used_pct"], 100.5, out)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), calls)

        # (b) hostError followed by automaticRestart opens a span even when VM now reports TERMINATED.
        with self.subTest(case="b_automatic_restart"), tempfile.TemporaryDirectory() as tmp:
            env, _, _, now = self._make_env(Path(tmp), trial_used=100000.0, through_offset_s=-10 * 3600)
            Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                json.dumps({"spans": {_iso(now - 5 * 86400): _iso(now - 4 * 86400)}}), encoding="utf-8",
            )
            (Path(tmp) / "vm_state.txt").write_text("TERMINATED", encoding="utf-8")
            (Path(tmp) / "ops.json").write_text(json.dumps([
                {"operationType": "compute.instances.start", "insertTime": _iso(now - 10 * 3600), "endTime": _iso(now - 10 * 3600)},
                {"operationType": "compute.instances.hostError", "insertTime": _iso(now - 9 * 3600), "endTime": _iso(now - 9 * 3600)},
                {"operationType": "compute.instances.automaticRestart", "insertTime": _iso(now - 8 * 3600), "endTime": _iso(now - 8 * 3600)},
            ]), encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertGreaterEqual(out["not_billed_yet"], 9 * 300, out)

        # (c) Same as (a) but bill cannot be read (403 projection).
        with self.subTest(case="c_projected_running_old_usage"), tempfile.TemporaryDirectory() as tmp:
            now = time.time()
            lg = {
                "at_ts": now - 3 * 86400,
                "through": now - 3 * 86400,
                "left_billed": 20100.0,
                "size": 400000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 60 * 86400,
                "earliest_expires_iso": _iso(now + 60 * 86400),
            }
            env, _, call_log, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg)
            Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                json.dumps({"spans": {_iso(now - 5 * 86400): _iso(now - 4 * 86400)}}), encoding="utf-8",
            )
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out["projected"], out)
            self.assertIn("100", out["closes_now"], out)
            self.assertGreaterEqual(out["used_pct"], 100.5, out)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), calls)

        # (d) Closed old run + empty events + VM TERMINATED far from limit: nothing closes.
        with self.subTest(case="d_terminated_old_usage"), tempfile.TemporaryDirectory() as tmp:
            env, _, call_log, now = self._make_env(Path(tmp), trial_used=100000.0, through_offset_s=-3 * 86400)
            Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                json.dumps({"spans": {_iso(now - 5 * 86400): _iso(now - 4 * 86400)}}), encoding="utf-8",
            )
            (Path(tmp) / "vm_state.txt").write_text("TERMINATED", encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["closes_now"], [], out)
            self.assertLess(out["not_billed_yet"], 3000, out)
            calls = self._read_calls(call_log)
            self.assertFalse(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertFalse(any(c["tool"] == "ont" for c in calls), calls)

        # (e) Old run ended 3d ago, VM started 2 min ago (lastStartTimestamp), no event: only ~2 min charged (120 KRW VM + 2100 KRW disk).
        with self.subTest(case="e_last_start_two_minutes_ago"), tempfile.TemporaryDirectory() as tmp:
            env, _, _, now = self._make_env(Path(tmp), trial_used=350000.0, through_offset_s=-3 * 86400)
            cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
            cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
            cfg["vm"]["krw_per_hour"] = 3600
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                json.dumps({"spans": {_iso(now - 4 * 86400): _iso(now - 3 * 86400)}}), encoding="utf-8",
            )
            (Path(tmp) / "vm_last_start.txt").write_text(_iso(now - 120), encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["closes_now"], [], out)
            self.assertGreaterEqual(out["not_billed_yet"], 2160, out)
            self.assertLessEqual(out["not_billed_yet"], 2400, out)

        # (f) Unreadable VM status falls back safely to running.
        with self.subTest(case="f_unreadable_status"), tempfile.TemporaryDirectory() as tmp:
            env, _, call_log, now = self._make_env(Path(tmp), trial_used=379900.0, through_offset_s=-3 * 86400)
            Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                json.dumps({"spans": {_iso(now - 5 * 86400): _iso(now - 4 * 86400)}}), encoding="utf-8",
            )
            (Path(tmp) / "vm_describe_fail.txt").write_text("1", encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertIn("100", out["closes_now"], out)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)

        # (g) hours.py --guard sees a running VM started 2h ago despite closed old runs and empty events. It counts from midnight
        # in Korea, so the clock is set: at noon and at 01:30 more than the hour of the limit is today's, at 00:30 only half of it.
        clocked = (
            "import runpy, sys, time; off = float(sys.argv[1]); real = time.time; time.time = lambda: real() + off; "
            "sys.argv = sys.argv[2:]; runpy.run_path(sys.argv[0], run_name='__main__')"
        )
        for clock, minutes, code in (("noon", 720, 75), ("half_past_one", 90, 75), ("half_past_midnight", 30, 0)):
            with self.subTest(case="g_hours_guard", clock=clock), tempfile.TemporaryDirectory() as tmp:
                env, _, _, now = self._make_env(Path(tmp), trial_used=100000.0)
                cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
                cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
                cfg["vm"]["day_hours"] = 1
                cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
                at = now - (now + 9 * 3600) % 86400 + minutes * 60
                Path(env["AP_CLOUD_USAGE_PATH"]).write_text(
                    json.dumps({"spans": {_iso(at - 5 * 86400): _iso(at - 4 * 86400)}}), encoding="utf-8",
                )
                (Path(tmp) / "vm_last_start.txt").write_text(_iso(at - 7200), encoding="utf-8")
                r = subprocess.run(
                    [sys.executable, "-I", "-B", "-c", clocked, str(at - now), str(CC_DIR / "hours.py"), "--guard"],
                    env=env, capture_output=True, text=True, timeout=20,
                )
                self.assertEqual(r.returncode, code, r.stdout + r.stderr)

    def _spans(self, tmp: Path, ops, *, status="TERMINATED", last_start=None, last_stop=None, cached=None, now=None):
        """effective_spans over the stand-in of Google: its operations, and what describe says (status None: unreadable)."""
        env, state_dir, _, _ = self._make_env(tmp)
        (tmp / "ops.json").write_text(json.dumps([
            {"operationType": kind, "insertTime": _iso(a), "endTime": _iso(b)} for kind, a, b in ops
        ]), encoding="utf-8")
        if cached is not None:
            (state_dir / "events.json").write_text(json.dumps(cached), encoding="utf-8")
        if status is None:
            (tmp / "vm_describe_fail.txt").write_text("1", encoding="utf-8")
        else:
            (tmp / "vm_state.txt").write_text(status, encoding="utf-8")
        for name, at in (("vm_last_start.txt", last_start), ("vm_last_stop.txt", last_stop)):
            if at is not None:
                (tmp / name).write_text(_iso(at), encoding="utf-8")
        hours = _load_hours()
        with unittest.mock.patch.dict(os.environ, env), contextlib.redirect_stderr(io.StringIO()):
            return hours.effective_spans({"name": "test-vm", "zone": "test-zone"}, hours.spans("test-vm", str(state_dir)), now=now)

    def test_deferred_stop_ends_the_run(self) -> None:
        # Google's own sequence of 2026-12-30 and 12-31: a run the guest ended, the timer of 3 hours that then finds the VM off,
        # and a run that the timer ended (the operation takes 50 s; its end is the end of the run).
        t = [dt.datetime.fromisoformat(s).timestamp() for s in (
            "2026-12-31T04:48:13+00:00", "2026-12-31T06:15:41+00:00", "2026-12-31T07:48:07+00:00",
            "2026-12-31T10:37:38+00:00", "2026-12-31T10:37:44+00:00", "2026-12-31T13:37:39+00:00", "2026-12-31T13:38:29+00:00")]
        ops = [
            ("start", t[0] - 8, t[0]),
            ("compute.instances.guestTerminate", t[1], t[1]),
            ("compute.instances.deferredStop", t[2], t[2]),
            ("start", t[3], t[4]),
            ("compute.instances.deferredStop", t[5], t[6]),
        ]
        want = [[t[0], t[1]], [t[4], t[6]]]
        # The event alone ends the run: describe gives no time here.
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(self._spans(Path(tmp), ops), want)
        # The next start is a run of its own, and the hours the VM was off are in no run.
        later = ops + [("start", t[6] + 36000, t[6] + 36000)]
        with tempfile.TemporaryDirectory() as tmp:
            self.assertEqual(self._spans(Path(tmp), later, status="RUNNING"), want + [[t[6] + 36000, None]])

    def test_unknown_stop_type_ends_where_google_says(self) -> None:
        now = time.time() // 1 - 10
        start, stop = now - 20 * 3600, now - 17 * 3600
        ops = [("start", start - 6, start), ("compute.instances.stopNobodyKnowsYet", stop - 50, stop)]
        for name, cached in (("read", None), ("kept_reading_from_before_the_stop", [[start, None]])):
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                got = self._spans(Path(tmp), ops, last_start=start, last_stop=stop, cached=cached, now=now)
                self.assertEqual(got, [[start, stop]])
        # No stop time at or after the start: off, and every hour until now counts.
        for name, last_stop in (("none", None), ("of_an_older_run", start - 3600)):
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                self.assertEqual(self._spans(Path(tmp), ops, last_stop=last_stop, now=now), [[start, now]])
        # Only TERMINATED ends a run: any other state, a state nobody knows and an unreadable one go on counting.
        for status in ("RUNNING", "STOPPING", "PENDING_STOP", "SUSPENDING", "SUSPENDED", "PROVISIONING", "STAGING", "REPAIRING", "NEW_STATE", "", None):
            with self.subTest(status=status), tempfile.TemporaryDirectory() as tmp:
                self.assertEqual(self._spans(Path(tmp), ops, status=status, last_start=start, last_stop=stop, now=now), [[start, None]])

    def test_unknown_start_type_still_counts_after_its_stop(self) -> None:
        now = time.time() // 1 - 10
        ops = [
            ("start", now - 30 * 3600, now - 30 * 3600),
            ("stop", now - 29 * 3600, now - 29 * 3600),
            ("compute.instances.startNobodyKnowsYet", now - 9 * 3600, now - 9 * 3600),
            ("stop", now - 7 * 3600, now - 7 * 3600),
        ]
        first = [now - 30 * 3600, now - 29 * 3600]
        with tempfile.TemporaryDirectory() as tmp:
            got = self._spans(Path(tmp), ops, last_start=now - 9 * 3600, last_stop=now - 7 * 3600, now=now)
            self.assertEqual(got, [first, [now - 9 * 3600, now - 7 * 3600]])
        # The run that the events already hold is not counted twice, though describe's start lies a moment before the event's end.
        with tempfile.TemporaryDirectory() as tmp:
            got = self._spans(Path(tmp), ops[:2], last_start=now - 30 * 3600 - 1, last_stop=now - 29 * 3600 - 1, now=now)
            self.assertEqual(got, [first])

    def test_unknown_stop_does_not_close_the_gate_while_the_export_stalls(self) -> None:
        for name, unreadable in (("terminated", False), ("unreadable", True)):
            with self.subTest(case=name), tempfile.TemporaryDirectory() as tmp:
                now = time.time()
                lg = {
                    "at_ts": now - 5 * 86400, "through": now - 5 * 86400, "left_billed": 72000.0, "size": 400000.0, "net": 0.0,
                    "earliest_expires_ts": now + 60 * 86400, "earliest_expires_iso": _iso(now + 60 * 86400),
                }
                env, state_dir, _, _ = self._make_env(Path(tmp), bq_mode="403", last_good=lg)
                begin = now - 5 * 86400 + 3600
                (Path(tmp) / "ops.json").write_text(json.dumps([
                    {"operationType": "start", "insertTime": _iso(begin), "endTime": _iso(begin)},
                    {"operationType": "compute.instances.stopNobodyKnowsYet", "insertTime": _iso(begin + 7200), "endTime": _iso(begin + 7200)},
                ]), encoding="utf-8")
                (Path(tmp) / "vm_state.txt").write_text("TERMINATED", encoding="utf-8")
                (Path(tmp) / "vm_last_stop.txt").write_text(_iso(begin + 7200), encoding="utf-8")
                if unreadable:
                    (Path(tmp) / "vm_describe_fail.txt").write_text("1", encoding="utf-8")
                r = subprocess.run([sys.executable, "-I", "-B", str(CC_DIR / "hours.py")], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(json.loads(r.stdout)["running"], unreadable, r.stdout + r.stderr)
                r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
                out = json.loads(r.stdout.splitlines()[0])
                # 5 days of disk (3500) and 2 hours (600), against 119 hours (35700).
                self.assertEqual(out["closes_now"], ["90"] if unreadable else [], out)
                self.assertAlmostEqual(out["not_billed_yet"], 3500 + (35700 if unreadable else 600), delta=5)

    def test_n2_ledger_unread_positive_exits_1_with_and_without_dry_and_still_stops(self) -> None:
        # Below 90%: both live and --dry exit 1 when ledger_unread > 0.
        with self.subTest(case="below_90"), tempfile.TemporaryDirectory() as tmp:
            env, _, _, now = self._make_env(Path(tmp), trial_used=100000.0)
            cfg = json.loads(Path(env["AP_CLOUD_COST_CONFIG"]).read_text(encoding="utf-8"))
            bad_line = b'{"rid":"r1","event":"reserve","at":"' + _iso(now - 60).encode() + b'","note":"\xff","usd_micros":1000000}\n'
            Path(cfg["vertex_ledger"]).write_bytes(bad_line)
            for extra in ([], ["--dry"]):
                r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY), *extra], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r.returncode, 1, (extra, r.stdout, r.stderr))
                out = json.loads(r.stdout.splitlines()[0])
                self.assertEqual(out["ledger_unread"], 1, out)

        # At 99%: ledger_unread > 0 still stops VM, sets hold, and exits 1.
        with self.subTest(case="at_99_still_stops"), tempfile.TemporaryDirectory() as tmp:
            env, _, call_log, now = self._make_env(Path(tmp), trial_used=396000.0)
            cfg = json.loads(Path(env["AP_CLOUD_COST_CONFIG"]).read_text(encoding="utf-8"))
            bad_line = b'{"rid":"r1","event":"reserve","at":"' + _iso(now - 60).encode() + b'","note":"\xff","usd_micros":1000000}\n'
            Path(cfg["vertex_ledger"]).write_bytes(bad_line)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["ledger_unread"], 1, out)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), calls)

    def _add_monthly_credit(self, env, tmp: Path, *, monthly_used: float, trial_expires_h: float, monthly_expires_h: float, now: float) -> None:
        cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
        cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
        cfg["credits"]["trial"]["expires_at"] = _iso(now + trial_expires_h * 3600)
        cfg["credits"]["monthly"] = {
            "pool": "gcp-gdp-monthly",
            "original_krw": 100000,
            "expires_at": _iso(now + monthly_expires_h * 3600),
        }
        cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
        store_path = tmp / "store_state.json"
        st_data = json.loads(store_path.read_text(encoding="utf-8"))
        st_data["floors"]["gcp-gdp-monthly"] = 10000000
        store_path.write_text(json.dumps(st_data), encoding="utf-8")
        feed_path = Path(env["AP_CREDIT_FEED_PATH"])
        feed_path.write_text(
            feed_path.read_text(encoding="utf-8").replace('"monthly": 0.0', f'"monthly": {monthly_used!r}'),
            encoding="utf-8",
        )

    def _set_feed_403(self, env) -> None:
        feed_path = Path(env["AP_CREDIT_FEED_PATH"])
        feed_path.write_text(
            feed_path.read_text(encoding="utf-8").replace("if 'ok' == \"403\":", 'if True:').replace('if "ok" == "403":', "if True:").replace("if 'ok' == '403':", "if True:"),
            encoding="utf-8",
        )

    def test_projected_credits_per_expiry_and_legacy_fallback(self) -> None:
        # (a) trial within 24 h (expired soon), monthly with money left and use < 90%: 403 must NOT close.
        with self.subTest(case="a_trial_expiring_monthly_good"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, state_dir, call_log, now = self._make_env(tmp, trial_used=380000.0)
            self._add_monthly_credit(env, tmp, monthly_used=10000.0, trial_expires_h=12.0, monthly_expires_h=30 * 24.0, now=now)
            r_live = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r_live.returncode, 0, r_live.stdout + r_live.stderr)
            out_live = json.loads(r_live.stdout.splitlines()[0])
            self.assertEqual(out_live["closes_now"], [], out_live)

            self._set_feed_403(env)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out.get("projected"), out)
            self.assertEqual(out["closes_now"], [], out)
            calls = self._read_calls(call_log)
            self.assertFalse(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertFalse(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), calls)

        # (b) both credits within 24 h: 403 closes and stops VM as today.
        with self.subTest(case="b_both_expiring"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, _, call_log, now = self._make_env(tmp, trial_used=380000.0)
            self._add_monthly_credit(env, tmp, monthly_used=10000.0, trial_expires_h=12.0, monthly_expires_h=18.0, now=now)
            r_live = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r_live.returncode, 0, r_live.stdout + r_live.stderr)
            self._set_feed_403(env)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out.get("projected"), out)
            self.assertIn("100", out["closes_now"], out)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)
            self.assertTrue(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in calls), calls)

        # (c) legacy last_good without "credits": keeps careful rule and closes on earliest_expires_ts < now + 86400.
        with self.subTest(case="c_legacy_state_no_credits"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            now = time.time()
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 90000.0,
                "size": 500000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 12 * 3600,
                "earliest_expires_iso": _iso(now + 12 * 3600),
            }
            env, _, call_log, _ = self._make_env(tmp, bq_mode="403", last_good=lg)
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertTrue(out.get("projected"), out)
            self.assertIn("100", out["closes_now"], out)
            calls = self._read_calls(call_log)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in calls), calls)

    def test_caps_amount_month_end_boundaries(self) -> None:
        caps = _load_caps()
        la = zoneinfo.ZoneInfo("America/Los_Angeles")
        self.assertEqual(caps.cap_amount(dt.datetime(2026, 12, 31, 20, 59, tzinfo=la), 200000.0, 5000.0, 150000.0, 30000.0), 325000.0)
        self.assertEqual(caps.cap_amount(dt.datetime(2026, 12, 31, 21, 0, tzinfo=la), 200000.0, 5000.0, 150000.0, 30000.0), 120000.0)
        self.assertEqual(caps.cap_amount(dt.datetime(2027, 1, 1, 0, 0, tzinfo=la), 200000.0, 5000.0, 150000.0, 30000.0), 320000.0)

    def test_caps_enforced_cases(self) -> None:
        import contextlib
        import io
        caps = _load_caps()
        la = zoneinfo.ZoneInfo("America/Los_Angeles")
        cases = [
            ("dyn_in_window", dt.datetime(2026, 12, 31, 21, 30, tzinfo=la), 300000.0, "ENFORCED", "CONFIGURED", 0, "expected", False),
            ("fixed_enforced", dt.datetime(2026, 12, 15, 12, 0, tzinfo=la), 300000.0, "CONFIGURED", "ENFORCED", 0, "ENFORCED", False),
            ("dyn_out_window_credit_left", dt.datetime(2026, 12, 15, 12, 0, tzinfo=la), 300000.0, "ENFORCED", "CONFIGURED", 1, "WRONG", True),
            ("dyn_out_window_low_credit", dt.datetime(2026, 12, 15, 12, 0, tzinfo=la), 380000.0, "ENFORCED", "CONFIGURED", 0, "expected", False),
        ]
        for label, when, trial_used, dyn_state, fixed_state, want_rc, want_text, want_wrong in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as td:
                tmp = Path(td)
                env, state_dir, _, _ = self._make_env(tmp, trial_used=trial_used, gross=5000.0)
                saved_env = {k: os.environ.get(k) for k in ("AP_CLOUD_COST_CONFIG", "AP_CLOUD_COST_STATE_DIR", "AP_CREDIT_FEED_PATH", "AP_CLOUD_USAGE_PATH", "PATH")}
                orig_g, orig_call = caps.g, caps.call
                try:
                    for k in saved_env:
                        os.environ[k] = env[k]
                    caps.g = lambda *a: "billingAccounts/FAKE" if a[:2] == ("billing", "projects") else ("111" if a[-1] == "--format=value(projectNumber)" and "example-main-proj" in a else ("222" if a[-1] == "--format=value(projectNumber)" else "fake-token"))
                    caps.call = lambda method, path, token, proj, body=None, _ds=dyn_state, _fs=fixed_state: (
                        {"amount": body["amount"], "spendCap": {"outputState": "CONFIGURED"}}
                        if method == "PATCH"
                        else {
                            "budgets": [
                                {
                                    "name": "billingAccounts/FAKE/budgets/1",
                                    "etag": "e1",
                                    "displayName": "cap-vertex",
                                    "budgetFilter": {"projects": ["projects/111"], "services": ["services/C7E2-9256-1C43"], "calendarPeriod": "MONTH"},
                                    "amount": {"specifiedAmount": {"units": "1000"}},
                                    "spendCap": {"outputState": _ds},
                                },
                                {
                                    "name": "billingAccounts/FAKE/budgets/2",
                                    "etag": "e2",
                                    "displayName": "cap-gemini-api",
                                    "budgetFilter": {"projects": ["projects/222"], "services": ["services/AEFD-7695-64FA"], "calendarPeriod": "MONTH"},
                                    "amount": {"specifiedAmount": {"units": "1000"}},
                                    "spendCap": {"outputState": _fs},
                                },
                            ]
                        }
                    )
                    buf = io.StringIO()
                    with contextlib.redirect_stdout(buf):
                        rc = caps.main(["--config", env["AP_CLOUD_COST_CONFIG"], "--state-dir", str(state_dir)], now=when)
                finally:
                    caps.g, caps.call = orig_g, orig_call
                    for k, v in saved_env.items():
                        if v is None:
                            os.environ.pop(k, None)
                        else:
                            os.environ[k] = v
                out = buf.getvalue()
                self.assertEqual(rc, want_rc, (label, out))
                self.assertIn(want_text, out, (label, out))
                self.assertEqual("WRONG" in out, want_wrong, (label, out))

    def test_gate_open_no_hold_verifies_request_before_opening(self) -> None:
        gate_py = CC_DIR / "gate.py"
        key = "act-rq-0123456789abcdef0123456789abcdef"
        cases = (
            ("missing", None, False),
            ("unverified", {"status": "current", "words_verified": False, "record": "rec:1", "kind": "order"}, False),
            ("no_record", {"status": "current", "words_verified": True, "record": "", "kind": "order"}, False),
            ("superseded", {"status": "superseded", "words_verified": True, "record": "rec:1", "kind": "order"}, False),
            ("question", {"status": "current", "words_verified": True, "record": "rec:1", "kind": "question"}, False),
            ("valid_order", {"status": "current", "words_verified": True, "record": "rec:1", "kind": "order"}, True),
        )
        for label, props, should_ok in cases:
            with self.subTest(case=label), tempfile.TemporaryDirectory() as td:
                tmp = Path(td)
                env, state_dir, _, _ = self._make_env(tmp, trial_used=365000.0)
                store_path = tmp / "store_state.json"
                reqs = {key: props} if props is not None else {}
                store_path.write_text(
                    json.dumps({"holds": [], "floors": {"gcp-free-trial": 1_000_000_000}, "requests": reqs}),
                    encoding="utf-8",
                )
                ro = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "open", key], env=env, capture_output=True, text=True)
                after = json.loads(store_path.read_text(encoding="utf-8"))
                if should_ok:
                    self.assertEqual(ro.returncode, 0, ro.stdout + ro.stderr)
                    self.assertEqual(after["floors"]["gcp-free-trial"], 10_000_000)
                    self.assertTrue((state_dir / "opened").is_file())
                else:
                    self.assertNotEqual(ro.returncode, 0, f"{label}: must refuse without valid request: {ro.stdout}")
                    self.assertEqual(after["floors"]["gcp-free-trial"], 1_000_000_000)
                    self.assertFalse((state_dir / "opened").exists())

    def test_expired_credit_excluded_from_size_live_and_projected(self) -> None:
        # Small valid monthly (15,000 orig, 5,000 used -> 10,000 left = 33.3% used) after large trial (400,000) expires.
        with self.subTest(case="small_monthly_after_expired_trial"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, _, call_log, now = self._make_env(tmp, trial_used=380000.0, expires_in_days=0.5, through_offset_s=-60.0)
            cfg = json.loads(Path(env["AP_CLOUD_COST_CONFIG"]).read_text(encoding="utf-8"))
            cfg["credits"]["monthly"] = {"pool": "gcp-gdp-monthly", "original_krw": 15000, "expires_at": _iso(now + 30 * 86400)}
            cfg["reserve_krw"] = 1000
            Path(env["AP_CLOUD_COST_CONFIG"]).write_text(json.dumps(cfg), encoding="utf-8")
            fp = Path(env["AP_CREDIT_FEED_PATH"])
            fp.write_text(fp.read_text(encoding="utf-8").replace('"monthly": 0.0', '"monthly": 5000.0'), encoding="utf-8")

            r_live = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r_live.returncode, 0, r_live.stdout + r_live.stderr)
            out_live = json.loads(r_live.stdout.splitlines()[0])
            self.assertEqual(out_live["credit_krw"], 15000, out_live)
            self.assertLess(out_live["used_pct"], 50.0, out_live)
            self.assertEqual(out_live["closes_now"], [], out_live)

            self._set_feed_403(env)
            r_proj = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r_proj.returncode, 1, r_proj.stdout + r_proj.stderr)
            out_proj = json.loads(r_proj.stdout.splitlines()[0])
            self.assertEqual(out_proj["credit_krw"], 15000, out_proj)
            self.assertLess(out_proj["used_pct"], 50.0, out_proj)
            self.assertEqual(out_proj["closes_now"], [], out_proj)
            self.assertFalse(any(c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold" for c in self._read_calls(call_log)))

        # All credits expired -> size 0 must NOT ZeroDivisionError and must trigger 100% close + VM stop.
        with self.subTest(case="all_expired_size_zero"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, _, call_log, _ = self._make_env(tmp, trial_used=100000.0, expires_in_days=0.5)
            r_live = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r_live.returncode, 0, r_live.stdout + r_live.stderr)
            out_live = json.loads(r_live.stdout.splitlines()[0])
            self.assertEqual(out_live["credit_krw"], 0, out_live)
            self.assertIn("100", out_live["closes_now"], out_live)
            self.assertTrue(any(c["tool"] == "gcloud" and c["args"][:3] == ["compute", "instances", "stop"] for c in self._read_calls(call_log)))

    def test_gate_open_empty_observations_fails_closed(self) -> None:
        gate_py = CC_DIR / "gate.py"
        key = "act-rq-0123456789abcdef0123456789abcdef"
        with tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, state_dir, _, _ = self._make_env(tmp, trial_used=365000.0)
            store_path = tmp / "store_state.json"
            store_path.write_text(json.dumps({"holds": [], "floors": {"gcp-free-trial": 1_000_000_000}}), encoding="utf-8")
            ont_bin = Path(env["PATH"].split(":")[0]) / "ont"
            orig_ont = ont_bin.read_text(encoding="utf-8")
            ont_bin.write_text(
                orig_ont.replace(
                    'elif sys.argv[1:] == ["get"]:',
                    'elif sys.argv[1:] == ["get"]:\n    print(json.dumps({"status": "ok", "result": {"objects": [{"head": 1, "observations": []}]}}))\n    sys.exit(0)\nelif sys.argv[1:] == ["__disabled_get__"]:',
                ),
                encoding="utf-8",
            )
            ro = subprocess.run([sys.executable, "-I", "-B", str(gate_py), "open", key], env=env, capture_output=True, text=True)
            after = json.loads(store_path.read_text(encoding="utf-8"))
            self.assertNotEqual(ro.returncode, 0, ro.stdout + ro.stderr)
            self.assertEqual(after["floors"]["gcp-free-trial"], 1_000_000_000)
            self.assertFalse((state_dir / "opened").exists())

    def test_expired_credit_does_not_fire_urgent_disk_finding_when_live_credit_remains(self) -> None:
        for exp_days in (0.5, -5.0):
            with self.subTest(trial_expires_days=exp_days), tempfile.TemporaryDirectory() as td:
                tmp = Path(td)
                env, _, call_log, now = self._make_env(tmp, trial_used=380000.0, expires_in_days=exp_days, through_offset_s=-60.0)
                cfg = json.loads(Path(env["AP_CLOUD_COST_CONFIG"]).read_text(encoding="utf-8"))
                cfg["credits"]["monthly"] = {"pool": "gcp-gdp-monthly", "original_krw": 15000, "expires_at": _iso(now + 30 * 86400)}
                cfg["reserve_krw"] = 1000
                Path(env["AP_CLOUD_COST_CONFIG"]).write_text(json.dumps(cfg), encoding="utf-8")
                fp = Path(env["AP_CREDIT_FEED_PATH"])
                fp.write_text(fp.read_text(encoding="utf-8").replace('"monthly": 0.0', '"monthly": 5000.0'), encoding="utf-8")

                r_live = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r_live.returncode, 0, r_live.stdout + r_live.stderr)
                live_findings = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "open_finding"]
                self.assertEqual(live_findings, [], f"live fired urgent open_finding: {live_findings}")

                self._set_feed_403(env)
                r_proj = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r_proj.returncode, 1, r_proj.stdout + r_proj.stderr)
                proj_findings = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "open_finding"]
                self.assertEqual(proj_findings, [], f"projected fired urgent open_finding: {proj_findings}")

    def test_disk_finding_distinguishes_same_day_repeat_from_lasting_refusal(self) -> None:
        for label, code, want_rc in (
            ("same_day_request_id_reused", "request_id_reused", 0),
            ("same_day_revision_conflict", "revision_conflict", 0),
            ("lasting_not_permitted", "not_permitted", 1),
        ):
            with self.subTest(case=label), tempfile.TemporaryDirectory() as td:
                env, _, _, _ = self._make_env(Path(td), trial_used=100000.0, expires_in_days=10.0)
                ont_bin = Path(env["PATH"].split(":")[0]) / "ont"
                orig_ont = ont_bin.read_text(encoding="utf-8")
                ont_bin.write_text(
                    orig_ont.replace(
                        'if at == "set_hold":',
                        f'if at == "open_finding":\n        print(json.dumps({{"status": "refused", "code": {code!r}}})); sys.exit(2)\n    if at == "set_hold":',
                    ),
                    encoding="utf-8",
                )
                r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
                self.assertEqual(r.returncode, want_rc, f"{label}: rc={r.returncode} out={r.stdout} err={r.stderr}")

    def test_passed_90_rearms_when_live_credit_set_shrinks_and_stays_when_unchanged(self) -> None:
        # Subtest A (live path): unchanged live set stays passed; expired trial leaving monthly at 95% re-arms and closes once.
        with self.subTest(case="live_rearm_and_no_reclose"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, state_dir, call_log, now = self._make_env(tmp, trial_used=380000.0, expires_in_days=10.0, through_offset_s=-60.0)
            cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
            cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
            cfg["credits"]["monthly"] = {"pool": "gcp-gdp-monthly", "original_krw": 15000, "expires_at": _iso(now + 30 * 86400)}
            cfg["reserve_krw"] = 1000
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            fp = Path(env["AP_CREDIT_FEED_PATH"])
            fp.write_text(fp.read_text(encoding="utf-8").replace('"monthly": 0.0', '"monthly": 14250.0'), encoding="utf-8")
            (state_dir / "watch-state.json").write_text(
                json.dumps({"passed": ["90"], "passed_90_credits": ["monthly", "trial"], "closing90_at": int(now - 7200)}),
                encoding="utf-8",
            )
            (state_dir / "opened").write_text(str(int(now - 3600)), encoding="utf-8")

            # Run 1: both credits live (95% used overall), unchanged set -> must NOT re-close.
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 0, r1.stdout + r1.stderr)
            out1 = json.loads(r1.stdout.splitlines()[0])
            self.assertEqual(out1["closes_now"], [], out1)
            self.assertEqual([c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"], [])

            # Run 2: trial expires (0.5d left), leaving only monthly at 95% used -> must re-arm and close "90".
            cfg["credits"]["trial"]["expires_at"] = _iso(now + 0.5 * 86400)
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertEqual(out2["credit_krw"], 15000, out2)
            self.assertEqual(out2["closes_now"], ["90"], out2)
            st2 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st2["passed"], ["90"], st2)
            self.assertEqual(st2.get("passed_90_credits"), ["monthly"], st2)
            holds2 = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(holds2), 1)

            # Run 3: live set still ["monthly"] at 95% -> must NOT re-close.
            r3 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r3.returncode, 0, r3.stdout + r3.stderr)
            out3 = json.loads(r3.stdout.splitlines()[0])
            self.assertEqual(out3["closes_now"], [], out3)
            holds3 = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(holds3), 1)

        # Subtest B (projected 403 path): same shrink triggers re-arm once; unchanged set stays passed.
        with self.subTest(case="projected_rearm_and_no_reclose"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            now = time.time()
            lg_both = {
                "at_ts": now - 60,
                "through": now - 60,
                "left_billed": 20750.0,
                "size": 415000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 10 * 86400,
                "earliest_expires_iso": _iso(now + 10 * 86400),
                "credits": {
                    "trial": {"left": 20000.0, "original": 400000.0, "expires_ts": now + 10 * 86400},
                    "monthly": {"left": 750.0, "original": 15000.0, "expires_ts": now + 30 * 86400},
                },
            }
            env, state_dir, call_log, _ = self._make_env(tmp, bq_mode="403", last_good=lg_both)
            (state_dir / "watch-state.json").write_text(
                json.dumps({"passed": ["90"], "passed_90_credits": ["monthly", "trial"], "last_good": lg_both}),
                encoding="utf-8",
            )
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 1, r1.stdout + r1.stderr)
            out1 = json.loads(r1.stdout.splitlines()[0])
            self.assertTrue(out1.get("projected"), out1)
            self.assertEqual(out1["closes_now"], [], out1)

            lg_exp = json.loads(json.dumps(lg_both))
            lg_exp["credits"]["trial"]["expires_ts"] = now + 0.5 * 86400
            lg_exp["earliest_expires_ts"] = now + 0.5 * 86400
            lg_exp["earliest_expires_iso"] = _iso(now + 0.5 * 86400)
            st_cur = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            st_cur["last_good"] = lg_exp
            (state_dir / "watch-state.json").write_text(json.dumps(st_cur), encoding="utf-8")

            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 1, r2.stdout + r2.stderr)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertTrue(out2.get("projected"), out2)
            self.assertEqual(out2["credit_krw"], 15000, out2)
            self.assertEqual(out2["closes_now"], ["90"], out2)
            st2 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st2.get("passed_90_credits"), ["monthly"], st2)

            r3 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r3.returncode, 1, r3.stdout + r3.stderr)
            out3 = json.loads(r3.stdout.splitlines()[0])
            self.assertEqual(out3["closes_now"], [], out3)
            holds = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(holds), 1)

        # Subtest C (legacy state fallback without passed_90_credits): infers previous credit set from last_good.credits.
        with self.subTest(case="legacy_passed_no_passed_90_credits"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, state_dir, call_log, now = self._make_env(tmp, trial_used=380000.0, expires_in_days=0.5, through_offset_s=-60.0)
            cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
            cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
            cfg["credits"]["monthly"] = {"pool": "gcp-gdp-monthly", "original_krw": 15000, "expires_at": _iso(now + 30 * 86400)}
            cfg["reserve_krw"] = 1000
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            fp = Path(env["AP_CREDIT_FEED_PATH"])
            fp.write_text(fp.read_text(encoding="utf-8").replace('"monthly": 0.0', '"monthly": 14250.0'), encoding="utf-8")
            lg = {
                "at_ts": now - 3600,
                "through": now - 3600,
                "left_billed": 20750.0,
                "size": 415000.0,
                "net": 0.0,
                "earliest_expires_ts": now + 0.5 * 86400,
                "earliest_expires_iso": _iso(now + 0.5 * 86400),
                "used_by_credit": {"trial": 380000.0, "monthly": 14250.0},
                "credits": {
                    "trial": {"left": 20000.0, "original": 400000.0, "expires_ts": now + 0.5 * 86400},
                    "monthly": {"left": 750.0, "original": 15000.0, "expires_ts": now + 30 * 86400},
                },
            }
            (state_dir / "watch-state.json").write_text(json.dumps({"passed": ["90"], "last_good": lg}), encoding="utf-8")
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["closes_now"], ["90"], out)
            st = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st.get("passed_90_credits"), ["monthly"], st)
            holds = [c for c in self._read_calls(call_log) if c["tool"] == "ont" and c.get("body", {}).get("action_type") == "set_hold"]
            self.assertEqual(len(holds), 1)

        # Subtest D (passed_from_opened): records passed_90_credits when "90" enters passed via opened file, then re-arms on shrink.
        with self.subTest(case="passed_from_opened_records_and_rearms"), tempfile.TemporaryDirectory() as td:
            tmp = Path(td)
            env, state_dir, call_log, now = self._make_env(tmp, trial_used=380000.0, expires_in_days=10.0, through_offset_s=-60.0)
            cfg_path = Path(env["AP_CLOUD_COST_CONFIG"])
            cfg = json.loads(cfg_path.read_text(encoding="utf-8"))
            cfg["credits"]["monthly"] = {"pool": "gcp-gdp-monthly", "original_krw": 15000, "expires_at": _iso(now + 30 * 86400)}
            cfg["reserve_krw"] = 1000
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            fp = Path(env["AP_CREDIT_FEED_PATH"])
            fp.write_text(fp.read_text(encoding="utf-8").replace('"monthly": 0.0', '"monthly": 14250.0'), encoding="utf-8")
            (state_dir / "watch-state.json").write_text(
                json.dumps({"passed": [], "closing90_at": int(now - 3600)}),
                encoding="utf-8",
            )
            (state_dir / "opened").write_text(str(int(now - 100)), encoding="utf-8")
            r1 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r1.returncode, 0, r1.stdout + r1.stderr)
            out1 = json.loads(r1.stdout.splitlines()[0])
            self.assertEqual(out1["closes_now"], [], out1)
            st1 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st1.get("passed"), ["90"], st1)
            self.assertEqual(st1.get("passed_90_credits"), ["monthly", "trial"], st1)

            cfg["credits"]["trial"]["expires_at"] = _iso(now + 0.5 * 86400)
            cfg_path.write_text(json.dumps(cfg), encoding="utf-8")
            r2 = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r2.returncode, 0, r2.stdout + r2.stderr)
            out2 = json.loads(r2.stdout.splitlines()[0])
            self.assertEqual(out2["closes_now"], ["90"], out2)
            st2 = json.loads((state_dir / "watch-state.json").read_text(encoding="utf-8"))
            self.assertEqual(st2.get("passed_90_credits"), ["monthly"], st2)


    def test_caps_call_refuses_redirect_without_contacting_target(self):
        import http.server, threading
        from unittest import mock
        caps, hits = _load_caps(), []

        class Target(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self): hits.append(self.path); self.send_response(200); self.end_headers(); self.wfile.write(b"{}")
            do_POST = do_GET

        tgt = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Target)
        threading.Thread(target=tgt.serve_forever, daemon=True).start()

        class Redir(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_a): pass
            def do_GET(self):
                self.send_response(302); self.send_header("Location", f"http://127.0.0.1:{tgt.server_port}/steal"); self.end_headers()
            def do_POST(self): self.rfile.read(int(self.headers.get("Content-Length", "0"))); self.do_GET()

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), Redir)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        try:
            with mock.patch.object(caps, "API", f"http://127.0.0.1:{srv.server_port}/"):
                for method in ("GET", "POST"):
                    with self.assertRaisesRegex(RuntimeError, rf"^{method} 302:"):
                        caps.call(method, "budgets", "tok", "proj", body={"a": 1} if method == "POST" else None)
            self.assertEqual(hits, [])
        finally:
            srv.shutdown(); srv.server_close(); tgt.shutdown(); tgt.server_close()


if __name__ == "__main__":
    unittest.main()
