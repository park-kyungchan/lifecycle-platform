#!/usr/bin/env python3
"""Tests for scripts/check-pg-stability-gate."""
import datetime as dt
import importlib.machinery
import importlib.util
import json
import os
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parents[1] / "scripts" / "check-pg-stability-gate"

loader = importlib.machinery.SourceFileLoader("check_pg_stability_gate", str(SCRIPT))
spec = importlib.util.spec_from_loader("check_pg_stability_gate", loader)
gate = importlib.util.module_from_spec(spec)
spec.loader.exec_module(gate)

BASE = gate.parse_utc(gate.BASELINE_START)
DAY = 86400
HOUR = 3600


def fmt(ts):
    return dt.datetime.fromtimestamp(int(ts), tz=dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def make_pass(key, service, ended_at, outcome="ok", members=None):
    if members is None:
        if service == "ap-deliver.service":
            members = [
                {"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""},
                {"member": "pg_ddl", "member_result": "ok", "reason_code": "ok", "detail": ""},
            ]
        elif service in ("ap-pg-dump-hot.service", "ap-pg-dump.service"):
            members = [{"member": "pg_dump", "member_result": "ok", "reason_code": "ok", "detail": ""}]
        else:
            members = [{"member": "backup", "member_result": "ok", "reason_code": "ok", "detail": ""}]
    return {
        "id": {"object_type": "service_pass", "native_key": key},
        "head": {
            "fields": {
                "service": {"kind": "value", "value": service},
                "ended_at": {"kind": "value", "value": fmt(ended_at)},
                "outcome": {"kind": "value", "value": outcome},
                "members": {"kind": "value", "value": members},
            }
        },
    }


def make_finding(key, detector, state="closed", first_seen_at=None, last_seen_at=None, ended_at=None,
                 summary="finding", evidence=""):
    fields = {
        "detector": {"kind": "value", "value": detector},
        "state": {"kind": "value", "value": state},
        "summary": {"kind": "value", "value": summary},
        "evidence": {"kind": "value", "value": evidence},
    }
    if first_seen_at is not None:
        fields["first_seen_at"] = {"kind": "value", "value": fmt(first_seen_at)}
    if last_seen_at is not None:
        fields["last_seen_at"] = {"kind": "value", "value": fmt(last_seen_at)}
    if ended_at is not None:
        fields["ended_at"] = {"kind": "value", "value": fmt(ended_at)}
    return {"id": {"object_type": "finding", "native_key": key}, "head": {"fields": fields}}


def make_intent(key="pg17-cutover", status="confirmed", confirmed_at=BASE,
                outcome="Cut over academy_memory to dedicated PG17 database academy_store",
                why="", constraints="", notes=""):
    fields = {
        "status": {"kind": "value", "value": status},
        "outcome": {"kind": "value", "value": outcome},
        "why": {"kind": "value", "value": why},
        "constraints": {"kind": "value", "value": constraints},
        "notes": {"kind": "value", "value": notes},
    }
    if confirmed_at is not None:
        fields["confirmed_at"] = {"kind": "value", "value": fmt(confirmed_at)}
    return {"id": {"object_type": "intent", "native_key": key}, "head": {"fields": fields}}


def build_clean_passes(start_ts, end_ts):
    """Build valid continuous passes for all 4 required services across [start_ts, end_ts]."""
    out = []
    cadences = {
        "ap-deliver.service": 3600,
        "ap-pg-dump-hot.service": 3600,
        "ont-backup.service": 3600,
        "ap-pg-dump.service": 86400,
    }
    idx = 0
    for svc, step in cadences.items():
        t = start_ts
        while t <= end_ts:
            idx += 1
            out.append(make_pass(f"sp-{svc}-{idx}", svc, t))
            t += step
    return out


class GateEvaluatorTests(unittest.TestCase):
    def test_script_is_executable_and_uses_authoritative_constants(self):
        mode = stat.S_IMODE(SCRIPT.stat().st_mode)
        self.assertTrue(mode & 0o111, oct(mode))
        self.assertEqual(gate.BASELINE_START, "2026-12-19T06:53:31Z")
        self.assertEqual(gate.REQUIRED_WINDOW_SECS, 1209600)

    def test_pass_full_14d_clean_window_with_confirmed_intent(self):
        now = BASE + 14 * DAY
        passes = build_clean_passes(BASE, now)
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertTrue(report["ok"], report)
        self.assertEqual(report["status"], "pass")
        self.assertEqual(report["reason_code"], "ok")
        self.assertEqual(report["reasons"], [])
        self.assertEqual(report["effective_start"], gate.BASELINE_START)
        self.assertEqual(report["window_secs"], 14 * DAY)
        self.assertEqual(report["cutover_intent"], "pg17-cutover")
        self.assertEqual(report["cutover_databases"], ["academy_store"])
        # Free-form intent text is never echoed in output.
        self.assertNotIn("Cut over academy_memory", json.dumps(report))

    def test_negative_window_under_14d(self):
        now = BASE + 14 * DAY - 1
        passes = build_clean_passes(BASE, now)
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertEqual(report["reason_code"], "gate_evidence_missing")
        self.assertIn("window_too_short", report["reasons"])

    def test_negative_pre_wiring_gap_reset(self):
        # First 3 days emit deliver=ok without pg_ddl; valid pg_ddl starts at day 3.
        # At day 15 (12d post-wiring), effective_start resets to day 3 -> FAIL.
        now = BASE + 15 * DAY
        passes = build_clean_passes(BASE, now)
        wire_at = BASE + 3 * DAY
        filtered = []
        for p in passes:
            svc = gate.head_field(p, "service")
            ts = gate.parse_utc(gate.head_field(p, "ended_at"))
            if svc == "ap-deliver.service" and ts < wire_at:
                filtered.append(make_pass(
                    gate.native_key(p),
                    svc,
                    ts,
                    members=[{"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""}],
                ))
            else:
                filtered.append(p)
        report = gate.evaluate_gate(filtered, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertEqual(report["effective_start"], fmt(wire_at))
        self.assertEqual(report["latest_post_gap_recovery_at"], fmt(wire_at))
        self.assertIn("window_too_short", report["reasons"])
        self.assertTrue(any(r["service"] == "ap-deliver.service" and r["kind"] == "start_boundary_gap"
                            for r in report["gap_resets"]))

        # Extending clean passes to day 17 (14d post-wiring) passes cleanly!
        now_pass = wire_at + 14 * DAY
        passes_ext = filtered + [
            p for p in build_clean_passes(now + HOUR, now_pass)
            if gate.head_field(p, "service") != "ap-pg-dump.service"
        ] + [make_pass("sp-daily-16", "ap-pg-dump.service", BASE + 16 * DAY),
             make_pass("sp-daily-17", "ap-pg-dump.service", BASE + 17 * DAY)]
        report_pass = gate.evaluate_gate(passes_ext, [], [make_intent()], now_pass)
        self.assertTrue(report_pass["ok"], report_pass)
        self.assertEqual(report_pass["effective_start"], fmt(wire_at))

    def test_negative_start_boundary_gap(self):
        # All services start 3h after baseline (> 7200s cadence for deliver/hot) at now = BASE + 14d.
        now = BASE + 14 * DAY
        passes = [
            p for p in build_clean_passes(BASE, now)
            if not (gate.head_field(p, "service") == "ap-deliver.service"
                    and gate.parse_utc(gate.head_field(p, "ended_at")) < BASE + 3 * HOUR)
        ]
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertEqual(report["effective_start"], fmt(BASE + 3 * HOUR))
        self.assertIn("window_too_short", report["reasons"])
        self.assertTrue(any(r["kind"] == "start_boundary_gap" and r["service"] == "ap-deliver.service"
                            for r in report["gap_resets"]))

    def test_negative_single_service_inter_pass_gap(self):
        # ont-backup.service misses passes for 5h (> 14400s) on day 6; other 3 services stay healthy.
        now = BASE + 15 * DAY
        gap_start = BASE + 6 * DAY
        gap_end = gap_start + 5 * HOUR
        passes = [
            p for p in build_clean_passes(BASE, now)
            if not (gate.head_field(p, "service") == "ont-backup.service"
                    and gap_start < gate.parse_utc(gate.head_field(p, "ended_at")) < gap_end)
        ]
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertEqual(report["effective_start"], fmt(gap_end))
        self.assertIn("window_too_short", report["reasons"])
        self.assertTrue(any(r["kind"] == "inter_pass_gap" and r["service"] == "ont-backup.service"
                            for r in report["gap_resets"]))

    def test_negative_unrecovered_trailing_end_boundary_gap_fails_immediately(self):
        # 20 clean days, then ap-pg-dump-hot.service stops 3h before now (> 7200s).
        now = BASE + 20 * DAY
        cutoff = now - 3 * HOUR
        passes = [
            p for p in build_clean_passes(BASE, now)
            if not (gate.head_field(p, "service") == "ap-pg-dump-hot.service"
                    and gate.parse_utc(gate.head_field(p, "ended_at")) > cutoff)
        ]
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertIn("trailing_gap", report["reasons"])
        hot_svc = report["services"]["ap-pg-dump-hot.service"]
        self.assertGreater(hot_svc["trailing_gap_secs"], 7200)

        # Daily dump trailing gap (> 93600s) also fails immediately.
        cutoff_daily = now - 93601
        passes_daily = [
            p for p in build_clean_passes(BASE, now)
            if not (gate.head_field(p, "service") == "ap-pg-dump.service"
                    and gate.parse_utc(gate.head_field(p, "ended_at")) > cutoff_daily)
        ]
        report_daily = gate.evaluate_gate(passes_daily, [], [make_intent()], now)
        self.assertFalse(report_daily["ok"])
        self.assertIn("trailing_gap", report_daily["reasons"])

    def test_negative_mid_window_failure_and_recovery_resets_clock(self):
        now = BASE + 15 * DAY
        fail_at = BASE + 10 * DAY
        passes = []
        for p in build_clean_passes(BASE, now):
            if (gate.head_field(p, "service") == "ap-pg-dump-hot.service"
                    and gate.parse_utc(gate.head_field(p, "ended_at")) == fail_at):
                passes.append(make_pass(
                    gate.native_key(p),
                    "ap-pg-dump-hot.service",
                    fail_at,
                    outcome="failed",
                    members=[{"member": "pg_dump", "member_result": "failed", "reason_code": "pg_dump_failed", "detail": ""}],
                ))
            else:
                passes.append(p)
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertEqual(report["latest_failure_at"], fmt(fail_at))
        self.assertEqual(report["effective_start"], fmt(fail_at))
        self.assertIn("window_too_short", report["reasons"])

    def test_negative_missing_pg_ddl_or_pg_dump_member_even_when_deliver_ok(self):
        now = BASE + 15 * DAY
        bad_at = BASE + 10 * DAY + 1800
        # Missing pg_ddl on ap-deliver.service with outcome=ok and deliver=ok.
        passes = build_clean_passes(BASE, now) + [
            make_pass(
                "sp-deliver-no-ddl",
                "ap-deliver.service",
                bad_at,
                outcome="ok",
                members=[{"member": "deliver", "member_result": "ok", "reason_code": "current", "detail": ""}],
            )
        ]
        report = gate.evaluate_gate(passes, [], [make_intent()], now)
        self.assertFalse(report["ok"])
        self.assertIn("missing_required_member", report["reasons"])
        self.assertEqual(len(report["missing_members"]), 1)
        self.assertEqual(report["missing_members"][0]["required_member"], "pg_ddl")

        # Missing pg_dump on ap-pg-dump.service (skipped counts as missing).
        passes_dump = build_clean_passes(BASE, now) + [
            make_pass(
                "sp-dump-skipped",
                "ap-pg-dump.service",
                bad_at,
                outcome="ok",
                members=[{"member": "pg_dump", "member_result": "skipped", "reason_code": "busy", "detail": ""}],
            )
        ]
        report_dump = gate.evaluate_gate(passes_dump, [], [make_intent()], now)
        self.assertFalse(report_dump["ok"])
        self.assertIn("missing_required_member", report_dump["reasons"])
        self.assertEqual(report_dump["missing_members"][0]["required_member"], "pg_dump")

    def test_negative_unresolved_finding_and_closed_finding_reset(self):
        now = BASE + 15 * DAY
        passes = build_clean_passes(BASE, now)
        # Open finding blocks gate immediately.
        for det in ("watch:delivery", "watch:backup", "pg_ddl_failed", "pg_corruption"):
            f = make_finding(f"f-{det}", det, state="open", first_seen_at=BASE + DAY, last_seen_at=BASE + DAY)
            report = gate.evaluate_gate(passes, [f], [make_intent()], now)
            self.assertFalse(report["ok"], det)
            self.assertIn("unresolved_findings", report["reasons"], det)

        # Closed historical finding inside window resets effective_start to ended_at.
        closed_at = BASE + 5 * DAY
        fc = make_finding("f-closed", "watch:delivery", state="closed",
                          first_seen_at=BASE + 4 * DAY, ended_at=closed_at)
        report_c = gate.evaluate_gate(passes, [fc], [make_intent()], now)
        self.assertFalse(report_c["ok"])
        self.assertEqual(report_c["effective_start"], fmt(closed_at))
        self.assertIn("window_too_short", report_c["reasons"])

        # Unrelated finding detector does NOT affect the gate.
        unrelated = make_finding("f-other", "watch:checks", state="open",
                                 first_seen_at=BASE + DAY, last_seen_at=BASE + DAY)
        report_ok = gate.evaluate_gate(passes, [unrelated], [make_intent()], now)
        self.assertTrue(report_ok["ok"], report_ok)

    def test_negative_absent_draft_or_corpus_cutover_intent(self):
        now = BASE + 14 * DAY
        passes = build_clean_passes(BASE, now)
        cases = [
            [],
            [make_intent(status="draft")],
            [make_intent(status="assumed")],
            [make_intent(confirmed_at=None)],
            [make_intent(outcome="Cut over academy_memory to dedicated PG17 database corpus")],
            [make_intent(outcome="Cut over academy_memory to PG17")],
            [make_intent(outcome="Improve watch timer hygiene")],
        ]
        for intents in cases:
            report = gate.evaluate_gate(passes, [], intents, now)
            self.assertFalse(report["ok"], intents)
            self.assertIn("cutover_intent_missing", report["reasons"], intents)


class GateCliTests(unittest.TestCase):
    def _write_fake_ont(self, directory, dataset, qualified=True):
        data_path = directory / "data.json"
        data_path.write_text(json.dumps(dataset))
        log_path = directory / "calls.jsonl"
        ont_path = directory / "ont"
        ont_path.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            f"data = json.load(open({str(data_path)!r}))\n"
            "body = json.load(sys.stdin)\n"
            f"with open({str(log_path)!r}, 'a') as lf:\n"
            "    lf.write(json.dumps({'argv': sys.argv[1:], 'body': body}) + '\\n')\n"
            "if sys.argv[-1] != 'search':\n"
            "    sys.exit(2)\n"
            "rows = data.get(body['object_type'], [])\n"
            "page_size = 200\n"
            "start = int(body.get('continuation', '0'))\n"
            "chunk = rows[start:start + page_size]\n"
            "cont = str(start + page_size) if start + page_size < len(rows) else None\n"
            f"qualified = {qualified!r}\n"
            "print(json.dumps({'status': 'ok', 'result': {'basis': {'qualified': qualified}, 'objects': chunk, 'continuation': cont}}))\n"
        )
        ont_path.chmod(0o755)
        return ont_path, log_path

    def test_cli_pages_read_only_and_handles_pass_and_unqualified(self):
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            now = BASE + 14 * DAY
            dataset = {
                "service_pass": build_clean_passes(BASE, now),
                "finding": [],
                "intent": [make_intent()],
            }
            ont_bin, log_path = self._write_fake_ont(d, dataset, qualified=True)
            cp = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), "--ont", str(ont_bin), "--now", fmt(now)],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(cp.returncode, 0, cp.stdout + cp.stderr)
            lines = cp.stdout.splitlines()
            self.assertEqual(len(lines), 1)
            report = json.loads(lines[0])
            self.assertTrue(report["ok"])
            calls = [json.loads(l) for l in log_path.read_text().splitlines()]
            self.assertTrue(len(calls) > 3, "expected paging over service_pass")
            self.assertTrue(all(c["argv"] == ["search"] for c in calls))

            # Unqualified store answer fails closed.
            ont_bad, _ = self._write_fake_ont(d, dataset, qualified=False)
            cp_bad = subprocess.run(
                [sys.executable, "-I", "-B", str(SCRIPT), "--ont", str(ont_bad), "--now", fmt(now)],
                capture_output=True, text=True, check=False,
            )
            self.assertEqual(cp_bad.returncode, 1)
            report_bad = json.loads(cp_bad.stdout)
            self.assertFalse(report_bad["ok"])
            self.assertEqual(report_bad["reason_code"], "gate_evidence_missing")
            self.assertEqual(report_bad["reasons"], ["store_unqualified"])


if __name__ == "__main__":
    unittest.main()
