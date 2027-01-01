"""Tests of scripts/recover-counts with a fake docker binary."""
import io, json, os, subprocess, sys, tarfile, tempfile, unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent.parent / "scripts" / "recover-counts"
FAKE_DOCKER = """#!/usr/bin/env python3
import json, os, re, sys
rows = json.loads(os.environ["FAKE_DB"])[sys.argv[sys.argv.index("-d") + 1]]
sql = sys.stdin.read()
if "FROM pg_class" in sql: print("\\n".join(rows))
elif m := re.search(r"SELECT count\\(\\*\\) FROM (.+)", sql): print(rows[m.group(1).strip()])
"""

class RecoverCountsTest(unittest.TestCase):
    def run_counts(self, db, dump_tables, live_tables):
        with tempfile.TemporaryDirectory(prefix="rc-") as td:
            root = Path(td); (root / "docker").write_text(FAKE_DOCKER, encoding="utf-8"); (root / "docker").chmod(0o755)
            tar_path = root / "f.tar"
            with tarfile.open(tar_path, "w") as tf:
                if dump_tables is not None:
                    raw = json.dumps({"schema": 1, "database": db, "tables": dump_tables}).encode("utf-8")
                    info = tarfile.TarInfo(f"{db}.counts.json"); info.size = len(raw); tf.addfile(info, io.BytesIO(raw))
            env = {**os.environ, "PATH": f"{root}:{os.environ['PATH']}", "FAKE_DB": json.dumps({db: live_tables})}
            return subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), str(tar_path), db], capture_output=True, text=True, env=env)

    def test_equal_more_less_and_missing_counts(self):
        base = {'"work"."a"': 3, '"work"."b"': 7}
        ok = self.run_counts("corpus", base, base)
        self.assertEqual((ok.returncode, ok.stdout.strip()), (0, "equal 2 tables []"))
        more = self.run_counts("corpus", base, {**base, '"work"."c"': 1})
        self.assertEqual(more.returncode, 1); self.assertIn('"work"."c": dump=missing db=1', more.stdout)
        less = self.run_counts("academy", base, {'"work"."a"': 3})
        self.assertEqual(less.returncode, 1); self.assertIn('"work"."b": dump=7 db=missing', less.stdout)
        missing = self.run_counts("corpus", None, base)
        self.assertEqual(missing.returncode, 1); self.assertIn("corpus.counts.json", missing.stdout + missing.stderr)

if __name__ == "__main__":
    unittest.main()
