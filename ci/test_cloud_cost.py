"""Stand-in tests for scripts/cloud-cost/ (watch.py, caps.py, ledger.py)."""
import datetime as dt
import importlib.machinery
import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import time
import unittest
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

        feed_path = tmp / "fake_feed.py"
        feed_path.write_text(
            f"""
import json
DATASET = "billing_export"
RESULT_TABLE = "cloud_report_result"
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
    if "invoice.month" in sql:
        return [{{"c": {gross!r}}}]
    return [{{"trial": {trial_used!r}, "monthly": 0.0, "net": {net!r}, "through": {through!r}, "fixed_daily_krw": {fixed_daily_krw!r}}}]
def store_row(pool):
    return {{"provider": "gcp", "pool_kind": "credit", "remaining_pct": 50, "remaining_units": "KRW-200000 of 400000", "priority": 1, "notes": "t", "budget_floor_usd_micros": 10000000}}
def request_of(item):
    return {{"parameters": {{"credit_pool": {{"object_type": "credit_pool", "native_key": item["pool"]}}, **{{k: v for k, v in item.items() if k != "pool"}}}}}}
""",
            encoding="utf-8",
        )

        call_log = tmp / "calls.jsonl"
        vm_state_file = tmp / "vm_state.txt"
        vm_state_file.write_text("RUNNING", encoding="utf-8")

        _write_exec(
            bin_dir / "gcloud",
            f"""#!/usr/bin/env python3
import json, sys, time
args = sys.argv[1:]
with open({str(call_log)!r}, "a") as fh:
    fh.write(json.dumps({{"t": time.time(), "tool": "gcloud", "args": args}}) + "\\n")
if args[:3] == ["compute", "operations", "list"]:
    print("[]")
elif args[:3] == ["compute", "instances", "stop"]:
    open({str(vm_state_file)!r}, "w").write({vm_status_after_stop!r})
elif args[:3] == ["compute", "instances", "describe"]:
    print(open({str(vm_state_file)!r}).read().strip())
""",
        )

        _write_exec(
            bin_dir / "ont",
            f"""#!/usr/bin/env python3
import json, sys, time
raw = sys.stdin.read()
body = json.loads(raw) if raw.strip() else {{}}
with open({str(call_log)!r}, "a") as fh:
    fh.write(json.dumps({{"t": time.time(), "tool": "ont", "args": sys.argv[1:], "body": body}}) + "\\n")
if {ont_sleep!r} > 0 and body.get("action_type") in ("set_hold", "upsert_credit_pool"):
    time.sleep({ont_sleep!r})
if sys.argv[1:] == ["search"]:
    print(json.dumps({{"status": "ok", "result": {{"objects": []}}}}))
else:
    print(json.dumps({{"status": "ok", "result": {{"edits": []}}}}))
""",
        )

        env = {
            **os.environ,
            "PATH": f"{bin_dir}:{os.environ.get('PATH', '')}",
            "AP_CLOUD_COST_CONFIG": str(cfg_path),
            "AP_CLOUD_COST_STATE_DIR": str(state_dir),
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
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(Path(tmp), trial_used=300000.0, gross=5000.0)
            r = subprocess.run([sys.executable, "-I", "-B", str(CAPS_PY), "--dry"], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout)
            self.assertEqual(out["caps"]["cap-gemini-api"], 1000)
            self.assertGreaterEqual(out["caps"]["cap-vertex"], 70000)
            self.assertEqual(out["caps"]["cap-vertex"] % 1000, 0)

    def test_billed_fixed_daily_includes_nat_in_state_projection_and_finding(self) -> None:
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
            self.assertIn("disks and Cloud NAT", summary)
            self.assertIn("~950 KRW/day", summary)

    def test_config_nat_rate_floors_fixed_daily_when_bill_missing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            env, _, _, _ = self._make_env(
                Path(tmp),
                trial_used=200000.0,
                fixed_daily_krw=0.0,
                nat_krw_per_day=200.0,  # 700 + 200 = 900
            )
            r = subprocess.run([sys.executable, "-I", "-B", str(WATCH_PY)], env=env, capture_output=True, text=True, timeout=20)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            out = json.loads(r.stdout.splitlines()[0])
            self.assertEqual(out["fixed_daily_krw"], 900)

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


if __name__ == "__main__":
    unittest.main()
