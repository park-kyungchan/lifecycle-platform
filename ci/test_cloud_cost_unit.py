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
                self.assertEqual((d / "watch-run.txt").read_text(), "watch\n")
                self.assertEqual((d / "caps-run.txt").read_text(), "caps\n")

    def test_unit_settings(self) -> None:
        svc_text = SVC.read_text(encoding="utf-8")
        svc = svc_text.splitlines()
        tmr = TMR.read_text(encoding="utf-8").splitlines()
        self.assertIn("WorkingDirectory=/var/lib/agent-platform/cloud-cost", svc)
        self.assertIn("StateDirectory=agent-platform/cloud-cost", svc)
        self.assertIn("StateDirectoryMode=0700", svc)
        self.assertIn("ReadWritePaths=/var/lib/agent-platform/cloud-cost", svc)
        self.assertEqual([l for l in svc if l.startswith("Environment=ONT_ROLE=")], ["Environment=ONT_ROLE=watch"])
        self.assertFalse(any(l.startswith("Slice=") for l in svc), "Slice=agents.slice must be removed")
        self.assertFalse(any(l.startswith("CPUQuota=") for l in svc), "CPUQuota= must be removed")
        self.assertNotIn("/root/workspace/work/", svc_text)
        exec_line = next(l for l in svc if l.startswith("ExecStart="))
        self.assertIn("/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/cloud-cost/watch.py", exec_line)
        self.assertIn("/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/cloud-cost/caps.py", exec_line)
        self.assertIn("OnCalendar=*-*-* *:35:00 UTC", tmr)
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
            self.assertEqual((d / "caps-run.txt").read_text(), "caps\n")
            self.assertEqual(r.returncode, 124)

    def test_no_project_ids_or_amounts_in_scripts_or_deploy(self) -> None:
        forbidden = [
            "project-" + "7a7ef156",
            "gen-lang-" + "client-0984006571",
            "403" + "070",
            "/root/workspace/work/",
        ]
        files = sorted(SCRIPTS.glob("*.py")) + [SVC, TMR]
        self.assertTrue(files)
        for path in files:
            text = path.read_text(encoding="utf-8")
            for needle in forbidden:
                self.assertNotIn(needle, text, f"forbidden string found in {path.relative_to(ROOT)}")


if __name__ == "__main__":
    unittest.main()
