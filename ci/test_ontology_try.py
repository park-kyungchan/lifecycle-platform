"""ontology/try over a fake docker and a fake engine: what it asks, what it prints, and that the copy is always dropped.
Run: python3 -I -B -m unittest discover -s ci -p 'test_ontology_try.py'
"""
import fcntl
import hashlib
import io
import json
import os
import signal
import subprocess
import sys
import tarfile
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
TRY = REPO / "ontology" / "try"
STORED = "stored-value"  # it stands in every key, row, parameter and error text; no output may hold it

DOCKER = r'''#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
here = Path(os.environ["FAKE"])
argv = sys.argv[sys.argv.index("ap-pg") + 1:]
text = sys.stdin.buffer.read().decode(errors="replace") if "psql" in argv or argv[0] == "sh" else ""
target = argv[argv.index("-d") + 1] if "-d" in argv else ""
case = json.loads((here / "case.json").read_text())
side = "candidate" if (here / "installed").exists() else "base"
with open(here / "log", "a") as log:
    log.write(json.dumps([argv[0], target, " ".join(argv) + " " + text]) + "\n")
if case.get("fail") and case["fail"] in " ".join(argv) + " " + text:
    print('ERROR:  23505\nDETAIL:  Key (key)=(stored-value) exists', file=sys.stderr)
    sys.exit(1)
if case.get("hang") and case["hang"] in " ".join(argv):
    (here / "hanging").touch()
    import time; time.sleep(60)
if argv[:2] == ["pg_restore", "-l"]:
    print("""; Archive
7; 2615 1 SCHEMA - work ont_engine
8; 0 0 COMMENT - SCHEMA work ont_engine
9; 2615 2 SCHEMA - corpus postgres
10; 1259 3 TABLE work heads ont_engine
11; 1259 4 TABLE corpus heads postgres
12; 0 5 TABLE DATA work heads_t_unit ont_engine
13; 0 6 TABLE DATA work history ont_engine
14; 0 7 TABLE DATA work action_log ont_engine
15; 0 8 TABLE DATA work action_edits ont_engine
16; 0 9 TABLE DATA work fn_calls ont_engine""")
elif "history" in argv:
    print("COPY work.history (sequence, key) FROM stdin;\n1\told\n2\tnew\n\\.\nSELECT 1;")
elif "action_log" in argv:
    print("COPY work.action_log (seq, action_type, actor, parameters, outcome) FROM stdin;")
    for row in case["submissions"]:
        print("\t".join(row).replace("\n", "\\n"))
    print("\\.")
elif "SELECT sequence FROM" in text:
    print("2")
elif "encode(bytes" in text:
    raw = (here / "base.json").read_bytes()
    import hashlib; print(raw.hex() + "|" + hashlib.sha256(raw).hexdigest())
elif "json_object_agg" in text:
    print(json.dumps({"object_unit": ["_key", "state"]}))
elif "hashtextextended" in text:
    print(json.dumps(["object_unit", 3, case[side]["digests"]]))
elif "ORDER BY _sequence DESC" in text:
    print(json.dumps(["unit", "stored-value-1"])); print(json.dumps(["unit", "stored-value-2"]))
'''

ONT = r'''#!/usr/bin/env python3
import hashlib, json, os, sys
from pathlib import Path
here = Path(os.environ["PATH"].split(":")[0]).parent
argv = sys.argv[1:]
case = json.loads((here / "case.json").read_text())
side = "candidate" if (here / "installed").exists() else "base"
if argv == ["--version"]:
    print("ont 0.1.0 " + "a" * 40); sys.exit()
if argv[:2] == ["schema", "check"]:
    sys.exit(0)
store = Path(argv[argv.index("--store") + 1])
assert json.loads((store / "backend.json").read_text())["database"].startswith("rehearse_")
command = argv[4:]
body = json.loads(sys.stdin.read() or "{}")
with open(here / "log", "a") as log:
    log.write(json.dumps(["ont", side, " ".join(command) + " " + json.dumps(body)]) + "\n")
if command[:2] == ["schema", "plan"]:
    raw = Path(command[2]).read_bytes()
    answer = {"changes": case["plan"], "to": {"sha256": hashlib.sha256(raw).hexdigest()}}
elif command[:2] == ["schema", "install"]:
    (here / "installed").touch(); answer = case.get("install", {"status": "ok"})
else:
    answer = case[side][" ".join(command) if command[0] != "render" else "render " + body["view"]]
if answer.get("status") == "broken":
    print("store_failure@src/x.rs:1 stored-value", file=sys.stderr); sys.exit(1)
print(json.dumps(answer)); sys.exit(2 if answer.get("status") == "refused" else 0)
'''


def schema(version, *functions):
    sql = {"kind": "sql", "parameters": {"unit": {"type": "string", "required": True}}}
    return {
        "domain": "work", "version": version, "namespace": {"instance": "i", "account": "a"}, "value_types": {},
        "object_types": {"unit": {"properties": {}}}, "action_types": {"add_unit": {}, "drop_unit": {}},
        "functions": {**{name: sql for name in functions}, "cost": {"program": ["ap"]}},
        "views": {"units": {"args": []}}, "grants": [{"role": "lead", "functions": list(functions)}],
    }


def rows(*states):
    return {"answer": [{"key": STORED, "state": state} for state in states], "elapsed_ms": 5}


def verdict(valid, *codes):
    return {"result": {"valid": valid, "edits": [{"id": STORED}], "criteria": [{"code": c, "message": STORED, "passed": False} for c in codes]}}


def side(**changed):
    return {"fn sql_a": rows("open", "done"), "fn sql_b": rows("open"), "render units": {"markdown": "<!-- ont:render units -->\n" + STORED, "rows": 1},
            "action validate": verdict(True), "digests": ["1", "2"], **{k.replace("__", " "): v for k, v in changed.items()}}


class OntologyTry(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        for name in ("bin", "dumps", "tmp"):
            (self.root / name).mkdir()
        for name, text in (("docker", DOCKER), ("ont", ONT)):
            (self.root / "bin" / name).write_text(text)
            (self.root / "bin" / name).chmod(0o755)
        with tarfile.open(self.root / "dumps" / "ap-pg-hot-20260101T000000Z.dump", "w") as tar:
            entry = tarfile.TarInfo("corpus.dump")
            entry.size = 4
            tar.addfile(entry, io.BytesIO(b"PGDM"))
        # The free space of a CI machine is not what these tests are about.
        self.program = self.root / "try"
        self.program.write_text(TRY.read_text().replace("MIN_FREE_BYTES = 10 * 1024**3", "MIN_FREE_BYTES = 0").replace(
            "REPO = Path(__file__).resolve().parent.parent", "REPO = Path(%r)" % str(REPO)))
        self.env = {"PATH": "%s:%s" % (self.root / "bin", os.environ["PATH"]), "FAKE": str(self.root), "TMPDIR": str(self.root / "tmp"),
                    "AP_PG_DIR": str(self.root)}

    def prepare(self, base=None, candidate=None, functions=("sql_a", "sql_b"), **case):
        actor = json.dumps({"role": "lead"})
        parameters = json.dumps({"text": STORED})
        case.setdefault("submissions", [["1", "add_unit", actor, parameters, "applied"], ["7", "add_unit", actor, parameters, "applied"],
                                        ["3", "gone_action", actor, parameters, "refused"]])
        (self.root / "case.json").write_text(json.dumps({"plan": [], "base": base or side(), "candidate": candidate or side(), **case}))
        (self.root / "base.json").write_text(json.dumps(schema(1, "sql_a", "sql_b")))
        self.candidate = self.root / "candidate.json"
        self.candidate.write_text(json.dumps(schema(2, *functions)))

    def trial(self, *options):
        done = subprocess.run([sys.executable, "-I", "-B", str(self.program), str(self.candidate), *options],
                              capture_output=True, text=True, env=self.env, timeout=60)
        self.assertNotIn(STORED, done.stdout + done.stderr)
        self.assertEqual(list((self.root / "tmp").iterdir()), [], "real data stays in no temporary file")
        return done.returncode, done.stdout, done.stderr

    def log(self):
        path = self.root / "log"
        return [json.loads(line) for line in path.read_text().splitlines()] if path.exists() else []

    def assert_dropped(self):
        statements = [text for program, target, text in self.log() if "DATABASE" in text]
        self.assertIn('DROP DATABASE IF EXISTS "rehearse_', statements[-1], statements)

    def test_the_same_answers_give_no_difference(self):
        self.prepare()
        code, out, err = self.trial()
        self.assertEqual((code, err), (0, ""), out)
        self.assertIn("| what | name | result | base | candidate |\n", out)
        self.assertIn("| plan | no change | same |  |  |", out)
        self.assertIn("| function | sql_a | same | 4 rows, 10 ms | 4 rows, 10 ms |", out)  # the two newest keys
        self.assertIn("| sql view | 1 others | same | 3 rows in all | 3 rows in all |", out)
        self.assertIn("| action | 1 submissions of 1 types | same | 1 valid |  |", out)
        self.assertIn("| action | drop_unit | not tried: no submission in the log |", out)
        self.assertIn("| function | cost | not tried: a program, not SQL |", out)
        self.assertEqual(out.splitlines()[-1], "ontology-try: complete; candidate work@2 sha256 %s; plan changes 0; differences 0; errors 0"
                         % hashlib.sha256(self.candidate.read_bytes()).hexdigest())

    def test_it_speaks_to_the_copy_alone_and_restores_no_log(self):
        self.prepare()
        self.trial()
        log = self.log()
        self.assertEqual({target for program, target, _ in log if program in ("psql", "pg_restore") and target}, {"postgres", "rehearse_ontology_try"})
        for program, target, text in log:
            if target == "postgres":  # scripts/ap-pg creates and drops the copy there
                self.assertRegex(text, r'(CREATE|DROP) DATABASE (IF EXISTS )?"rehearse_ontology_try"')
        listed = next(text for program, _, text in log if program == "sh")
        self.assertIn("TABLE DATA work heads_t_unit", listed)
        for left_out in ("corpus", "TABLE DATA work history", "TABLE DATA work action_log", "action_edits", "fn_calls"):
            self.assertNotIn(left_out, listed)
        history = next(text for _, _, text in log if "COPY work.history" in text)
        self.assertIn("2\tnew", history)
        self.assertNotIn("1\told", history)
        self.assert_dropped()

    def test_each_kind_of_difference_is_named(self):
        self.prepare(plan=[{"pointer": "/functions/sql_b", "kind": "removed", "breaking": True, "heads": 2}], functions=("sql_a", "sql_c"),
                     candidate=side(fn__sql_a=rows("open", "changed"), fn__sql_c=rows(), action__validate=verdict(False, "too_late"), digests=["1", "9"]))
        code, out, _ = self.trial()
        self.assertEqual(code, 0, out)
        for row in ("| plan | /functions/sql_b | removed | 2 heads | breaking |", "| function | sql_a | 1 rows differ |",
                    "| function | sql_b | removed | 2 rows, 10 ms |  |", "| function | sql_c | new |  | 0 rows",
                    "| sql view | object_unit | other values in state | 3 rows | 3 rows |",
                    "| action | add_unit | another verdict | valid | refused too_late |"):
            self.assertIn(row, out)
        self.assertRegex(out.splitlines()[-1], r"plan changes 1; differences 5; errors 0$")

    def test_a_new_member_does_not_hide_that_the_rows_are_the_same(self):
        self.prepare(candidate=side(fn__sql_b={"answer": [{"key": STORED, "state": "open", "added": 1}], "elapsed_ms": 5}))
        self.assertIn("| function | sql_b | members +added |", self.trial()[1])

    def test_a_refusal_is_a_difference_and_a_failure_an_error(self):
        self.prepare(candidate=side(fn__sql_a={"status": "refused", "code": "not_granted"}, fn__sql_b={"status": "refused", "code": "function_sql_refused"},
                                    render__units={"status": "broken"}))
        code, out, _ = self.trial()
        self.assertEqual(code, 1, out)
        self.assertIn("| function | sql_a | refused not_granted |", out)
        self.assertIn("| function | sql_b | error function_sql_refused |", out)
        self.assertIn("| view | units | error store_failure@src/x.rs:1 |", out)
        self.assertRegex(out.splitlines()[-1], r"differences 3; errors 2$")

    def test_the_copy_is_dropped_after_a_failure_at_every_step(self):
        for fail in ("CREATE DATABASE", "-l", "--section=data", "-t history", "ANALYZE", "encode(bytes", "hashtextextended", "TRUNCATE"):
            with self.subTest(fail=fail):
                for name in ("log", "installed"):
                    (self.root / name).unlink(missing_ok=True)
                self.prepare(fail=fail)
                code, out, err = self.trial()
                self.assertEqual(code, 2, out)
                self.assertRegex(err, r"^ontology-try: stopped at [\w-]+: \w+\n$")
                self.assertNotIn("complete;", out)
                self.assert_dropped()

    def test_a_refused_install_ends_the_trial_by_its_code(self):
        self.prepare(install={"status": "refused", "code": "breaking_change_has_heads"})
        code, _, err = self.trial()
        self.assertEqual((code, err), (2, "ontology-try: stopped at install: breaking_change_has_heads\n"))
        self.assert_dropped()

    def test_the_copy_is_dropped_after_a_signal(self):
        self.prepare(hang="--section=data")
        running = subprocess.Popen([sys.executable, "-I", "-B", str(self.program), str(self.candidate)], env=self.env,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        for _ in range(300):
            if (self.root / "hanging").exists():
                break
            time.sleep(0.1)
        running.send_signal(signal.SIGTERM)
        _, err = running.communicate(timeout=30)
        self.assertEqual((running.returncode, err), (2, "ontology-try: stopped at signal: signal_15\n"))
        self.assert_dropped()

    def test_no_other_database_is_named(self):
        self.prepare()
        for name in ("corpus", "postgres", "rehearse_", "rehearse_x;", "Rehearse_x", "rehearse_x\n"):
            self.assertEqual(self.trial("--database", name)[::2], (2, "ontology-try: stopped at start: database_is_not_rehearse\n"), name)
        self.assertEqual(self.log(), [])

    def test_a_second_trial_leaves_the_copy_of_the_first(self):
        self.prepare()
        with open(self.root / "ontology-try.lock", "a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX)
            self.assertEqual(self.trial()[::2], (2, "ontology-try: stopped at start: another_trial_runs\n"))
        self.assertEqual(self.log(), [])


if __name__ == "__main__":
    unittest.main()
