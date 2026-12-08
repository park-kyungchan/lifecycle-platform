"""Unit tests for the 20-case v2-incidents deterministic eval suite."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
RUNNER = REPO / "evals" / "v2-incidents" / "run.py"
CASES = REPO / "evals" / "v2-incidents" / "cases.json"
SCHEMA = REPO / "ontology" / "work.schema.json"
ROLES_SRC = REPO / "deploy" / "roles.json"


class V2IncidentsEvalTest(unittest.TestCase):
    def test_twenty_cases_present_and_pass(self):
        data = json.loads(CASES.read_text(encoding="utf-8"))
        self.assertEqual(len(data["cases"]), 20)
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(RUNNER)],
            text=True,
            capture_output=True,
            timeout=120,
        )
        self.assertEqual(proc.returncode, 0, f"stderr={proc.stderr}\nstdout={proc.stdout}")
        summary = json.loads(proc.stdout)
        self.assertEqual(summary["total"], 20)
        self.assertEqual(summary["passed"], 20)
        self.assertEqual(summary["pass_rate"], 1.0)
        self.assertEqual(len(summary["cases"]), 20)
        for c in summary["cases"]:
            self.assertTrue(c["passed"], f"case failed: {c}")

    def test_record_eval_run_against_scratch_store(self):
        ont_bin = os.environ.get("ONT_BIN") or ("/usr/local/bin/ont" if os.access("/usr/local/bin/ont", os.X_OK) else shutil.which("ont"))
        if not ont_bin:
            self.skipTest("ont binary not available")
        with tempfile.TemporaryDirectory(prefix="test-v2-eval-record-") as tmp:
            store = Path(tmp) / "store"
            store.mkdir(mode=0o700)
            all_roles = sorted(json.loads(ROLES_SRC.read_text(encoding="utf-8"))["principals"]["uid:0"])
            principals = {"uid:0": all_roles}
            if os.geteuid() != 0:
                principals[f"uid:{os.geteuid()}"] = all_roles
            roles_file = store / "roles.json"
            roles_file.write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
            roles_file.chmod(0o644)
            env = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE")}
            inst = subprocess.run(
                [ont_bin, "--store", str(store), "schema", "install", str(SCHEMA)],
                text=True,
                capture_output=True,
                env=env,
                timeout=30,
            )
            self.assertEqual(inst.returncode, 0, inst.stdout + inst.stderr)
            proc = subprocess.run(
                [sys.executable, "-I", "-B", str(RUNNER), "--record", "--store", str(store)],
                text=True,
                capture_output=True,
                env=env,
                timeout=120,
            )
            self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
            summary = json.loads(proc.stdout)
            self.assertEqual(summary["passed"], 20)
            self.assertEqual(summary["recorded"]["status"], "ok")
            self.assertEqual(summary["recorded"]["result"]["outcome"], "applied")


if __name__ == "__main__":
    unittest.main()
