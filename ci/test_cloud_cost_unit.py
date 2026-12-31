"""Tests of deploy/ap-cloud-cost.{service,timer} and repo hygiene for scripts/cloud-cost/."""
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEPLOY = ROOT / "deploy"
SCRIPTS = ROOT / "scripts" / "cloud-cost"
SVC, TMR = DEPLOY / "ap-cloud-cost.service", DEPLOY / "ap-cloud-cost.timer"


def _exec_script(svc: Path) -> str:
    line = next(l for l in svc.read_text(encoding="utf-8").splitlines() if l.startswith("ExecStart="))
    m = re.fullmatch(r"ExecStart=/bin/bash -c '(.+)'", line)
    if not m:
        raise AssertionError(f"unexpected ExecStart: {line}")
    return m.group(1).replace("$$", "$")


ALLOWED_LARGE_NUMBERS = {
    "86400",       # seconds in a day
    "10000000",    # USUAL credit pool floor (usd_micros)
    "1000000000",  # SHUT credit pool floor (usd_micros)
}
_PATTERNS = (
    ("gcp project id", re.compile(r"\bproject-[0-9a-f]{8}(?:-[0-9a-f]+)+\b")),
    ("gen-lang-client project id", re.compile(r"\bgen-lang-client-\d+\b")),
    ("gcp billing service id", re.compile(r"\b[0-9A-F]{4}-[0-9A-F]{4}-[0-9A-F]{4}\b")),
)
_BARE_NUM = re.compile(r"(?<![A-Za-z0-9_.-])\d[\d_]{4,}(?![A-Za-z0-9_.-])")


def _hygiene_violations(text: str) -> list[str]:
    hits = []
    if "/root/workspace/work/" in text:
        hits.append("task dir path: /root/workspace/work/")
    for label, pat in _PATTERNS:
        for m in pat.findall(text):
            hits.append(f"{label}: {m}")
    for m in _BARE_NUM.findall(text):
        digits = m.replace("_", "")
        if len(digits) >= 5 and digits not in ALLOWED_LARGE_NUMBERS:
            hits.append(f"large bare number: {m}")
    return hits


class CloudCostUnitTest(unittest.TestCase):
    def test_exec_start_runs_both_and_fails_if_either_fails(self) -> None:
        raw_script = _exec_script(SVC)
        for rc_w, rc_c in ((0, 0), (1, 0), (0, 1), (1, 1)):
            with self.subTest(watch=rc_w, caps=rc_c), tempfile.TemporaryDirectory() as tmp:
                d = Path(tmp)
                installed = d / "scripts" / "cloud-cost"
                installed.mkdir(parents=True)
                (installed / "watch.py").write_text(f"import sys; open('order','a').write('w'); print('watch'); sys.exit({rc_w})\n")
                (installed / "caps.py").write_text(f"import sys; open('order','a').write('c'); print('caps'); sys.exit({rc_c})\n")
                script = raw_script.replace(
                    "/root/workspace/platforms/lifecycle-platform/scripts/cloud-cost",
                    str(installed),
                )
                r = subprocess.run(["bash", "-c", script], cwd=d, capture_output=True, text=True)
                self.assertEqual(r.returncode == 0, (rc_w, rc_c) == (0, 0), (rc_w, rc_c, r.returncode))
                self.assertEqual((d / "order").read_text(), "wc")
                self.assertEqual(r.stdout, "watch\ncaps\n")

    def test_unit_settings(self) -> None:
        svc_text = SVC.read_text(encoding="utf-8")
        svc = svc_text.splitlines()
        tmr = TMR.read_text(encoding="utf-8").splitlines()
        self.assertIn("WorkingDirectory=/var/lib/agent-platform/cloud-cost", svc)
        self.assertIn("StateDirectory=agent-platform/cloud-cost", svc)
        self.assertIn("StateDirectoryMode=0700", svc)
        self.assertIn("ReadWritePaths=/var/lib/agent-platform/cloud-cost", svc)
        self.assertIn("StandardOutput=journal", svc)
        self.assertIn("StandardError=journal", svc)
        self.assertNotIn("watch-run.txt", svc_text)
        self.assertNotIn("caps-run.txt", svc_text)
        self.assertEqual([l for l in svc if l.startswith("Environment=ONT_ROLE=")], ["Environment=ONT_ROLE=watch"])
        self.assertFalse(any(l.startswith("Slice=") for l in svc), "Slice=agents.slice must be removed")
        self.assertFalse(any(l.startswith("CPUQuota=") for l in svc), "CPUQuota= must be removed")
        self.assertNotIn("/root/workspace/work/", svc_text)
        exec_line = next(l for l in svc if l.startswith("ExecStart="))
        self.assertIn("/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/cloud-cost/watch.py", exec_line)
        self.assertIn("/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/cloud-cost/caps.py", exec_line)
        self.assertIn("OnCalendar=*-*-* *:44:00 UTC", tmr)
        self.assertIn("Persistent=true", tmr)

    def test_watch_timeout_bound_and_124(self) -> None:
        raw_script = _exec_script(SVC)
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            installed = d / "scripts" / "cloud-cost"
            installed.mkdir(parents=True)
            stub = d / "timeout"
            stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" > timeout.args\nexit 124\n")
            stub.chmod(0o755)
            (installed / "watch.py").write_text("open('order','a').write('w')\n")
            (installed / "caps.py").write_text("open('order','a').write('c'); print('caps')\n")
            script = raw_script.replace(
                "/root/workspace/platforms/lifecycle-platform/scripts/cloud-cost",
                str(installed),
            )
            env = {**os.environ, "PATH": f"{d}:{os.environ.get('PATH', '')}"}
            r = subprocess.run(["bash", "-c", script], cwd=d, env=env, capture_output=True, text=True)
            self.assertTrue((d / "timeout.args").exists(), "timeout was not invoked before watch.py")
            self.assertEqual(
                (d / "timeout.args").read_text(),
                f"-k 10 900 /usr/bin/python3 -I -B {installed / 'watch.py'}\n",
            )
            self.assertEqual((d / "order").read_text(), "c")
            self.assertEqual(r.stdout, "caps\n")
            self.assertEqual(r.returncode, 124)

    def test_no_project_ids_or_amounts_in_scripts_or_deploy(self) -> None:
        files = sorted(SCRIPTS.glob("*.py")) + [SVC, TMR]
        self.assertTrue(files)
        for path in files:
            text = path.read_text(encoding="utf-8")
            violations = _hygiene_violations(text)
            self.assertEqual(violations, [], f"hygiene violation(s) in {path.relative_to(ROOT)}: {violations}")

    def test_hygiene_patterns_catch_planted_invented_values(self) -> None:
        planted = [
            "project-deadbeef-1234-5678-9ab",
            "gen-lang-client-1234567890",
            "DEAD-BEEF-0123",
            "limit = 123456",
            "path = '/root/workspace/work/example'",
        ]
        for sample in planted:
            self.assertTrue(_hygiene_violations(sample), f"expected violation for {sample!r}")
        for allowed in ("DAY = 86400", "USUAL = 10_000_000", "SHUT = 1_000_000_000"):
            self.assertEqual(_hygiene_violations(allowed), [], f"unexpected violation for {allowed!r}")


if __name__ == "__main__":
    unittest.main()
