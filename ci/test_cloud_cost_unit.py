"""Tests of deploy/ap-cloud-cost.{service,timer}."""
import os
import re, subprocess, tempfile, unittest
from pathlib import Path
DEPLOY = Path(__file__).resolve().parent.parent / "deploy"
SVC, TMR = DEPLOY / "ap-cloud-cost.service", DEPLOY / "ap-cloud-cost.timer"
def _exec_script(svc: Path) -> str:
    line = next(l for l in svc.read_text(encoding="utf-8").splitlines() if l.startswith("ExecStart="))
    m = re.fullmatch(r"ExecStart=/bin/bash -c '(.+)'", line)
    if not m:
        raise AssertionError(f"unexpected ExecStart: {line}")
    return m.group(1).replace("$$", "$")
class CloudCostUnitTest(unittest.TestCase):
    def test_exec_start_runs_both_and_fails_if_either_fails(self) -> None:
        script = _exec_script(SVC)
        for rc_w, rc_c in ((0, 0), (1, 0), (0, 1), (1, 1)):
            with self.subTest(watch=rc_w, caps=rc_c), tempfile.TemporaryDirectory() as tmp:
                d = Path(tmp)
                (d / "watch.py").write_text(f"import sys; open('order','a').write('w'); print('watch'); sys.exit({rc_w})\n")
                (d / "caps.py").write_text(f"import sys; open('order','a').write('c'); print('caps'); sys.exit({rc_c})\n")
                r = subprocess.run(["bash", "-c", script], cwd=d, capture_output=True, text=True)
                self.assertEqual(r.returncode == 0, (rc_w, rc_c) == (0, 0), (rc_w, rc_c, r.returncode))
                self.assertEqual((d / "order").read_text(), "wc")
                self.assertEqual((d / "watch-run.txt").read_text(), "watch\n")
                self.assertEqual((d / "caps-run.txt").read_text(), "caps\n")
    def test_unit_settings(self) -> None:
        svc = SVC.read_text(encoding="utf-8").splitlines()
        tmr = TMR.read_text(encoding="utf-8").splitlines()
        self.assertIn("WorkingDirectory=/root/workspace/work/ws-opus56-brain/cloud-cost", svc)
        self.assertEqual([l for l in svc if l.startswith("Environment=ONT_ROLE=")], ["Environment=ONT_ROLE=watch"])
        self.assertIn("OnCalendar=*-*-* *:35:00 UTC", tmr)
        self.assertIn("Persistent=true", tmr)
    def test_watch_timeout_bound_and_124(self) -> None:
        script = _exec_script(SVC)
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            stub = d / "timeout"
            stub.write_text("#!/bin/sh\nprintf '%s\\n' \"$*\" > timeout.args\nexit 124\n")
            stub.chmod(0o755)
            (d / "watch.py").write_text("open('order','a').write('w')\n")
            (d / "caps.py").write_text("open('order','a').write('c'); print('caps')\n")
            env = {**os.environ, "PATH": f"{d}:{os.environ.get('PATH', '')}"}
            r = subprocess.run(["bash", "-c", script], cwd=d, env=env, capture_output=True, text=True)
            self.assertTrue((d / "timeout.args").exists(), "timeout was not invoked before watch.py")
            self.assertEqual((d / "timeout.args").read_text(), "-k 10 900 python3 watch.py\n")
            self.assertEqual((d / "order").read_text(), "c")
            self.assertEqual((d / "caps-run.txt").read_text(), "caps\n")
            self.assertEqual(r.returncode, 124)
if __name__ == "__main__":
    unittest.main()
