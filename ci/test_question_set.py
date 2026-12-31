"""Tests of the question set, evals/questions/run, and of its fixture builder, ci/question_set/build
(specs/evals/questions.md), on a synthetic store of the second core and on fakes of `ont`.

The tests that build the fixture need the `ont` that `check` found or built (ONT_BIN); the fixture is built
once per run. Every temporary file is under one directory that the run removes.
Run (by `check`): ONT_BIN=<ont> python3 -I -B -m unittest discover -s ci -p 'test_question_set.py'
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent
RUN = ROOT / "evals" / "questions" / "run"
CASES = ROOT / "evals" / "questions" / "cases.json"
BASELINE = ROOT / "evals" / "questions" / "baseline.json"
BUILD = HERE / "question_set" / "build"
SCHEMA = ROOT / "ontology" / "work.schema.json"
SPEC = ROOT / "specs" / "evals" / "questions.md"
README = ROOT / "evals" / "README.md"
ONT = os.environ.get("ONT_BIN", "")
WORDS = re.compile(r"(?i)\b(julianday|strftime|datetime|date|time|unixepoch|random|json_object|json_group_array|json_tree|limit|"
                   r"heads|history|action_log|fn_calls|schema_installs|sqlite_schema)\b|->")
PRIVATE = re.compile(r"/(root|home|var|etc|tmp|srv|mnt|Users)/|palantirkc|vps://")
SCRATCH = None
FIXTURE = None


def setUpModule():
    global SCRATCH
    SCRATCH = Path(tempfile.mkdtemp(prefix="question-set-"))


def tearDownModule():
    shutil.rmtree(SCRATCH, ignore_errors=True)


def scratch():
    return Path(tempfile.mkdtemp(dir=SCRATCH))


def run(*args, env=None):
    p = subprocess.run([sys.executable, "-I", "-B", str(RUN), *map(str, args)], text=True, capture_output=True, timeout=600,
                       env=env, cwd=ROOT)
    return p.returncode, lines_of(p.stdout), p


def lines_of(text):
    """The JSON lines of an output; an output that is one indented document (the probe) has none."""
    try:
        return [json.loads(line) for line in text.splitlines() if line.strip()]
    except ValueError:
        return []


def fixture(test):
    """The fixture store, built once per run with ONT_BIN."""
    global FIXTURE
    test.assertTrue(ONT and os.access(ONT, os.X_OK), "ONT_BIN names no executable `ont`")
    if FIXTURE is None:
        out = SCRATCH / "fixture"
        p = subprocess.run([sys.executable, "-I", "-B", str(BUILD), "--ont", ONT, "--schema", str(SCHEMA), "--out", str(out)],
                           text=True, capture_output=True, timeout=1200)
        test.assertEqual(p.returncode, 0, (p.stdout, p.stderr))
        test.assertEqual(json.loads(p.stdout.splitlines()[-1]), {"actions": 41, "sql_store": str(out / "store"), "status": "ok"})
        FIXTURE = out / "store"
    return FIXTURE


def private_tmp():
    """An environment whose TMPDIR is an empty directory of its own, so that a probe left behind shows."""
    tmp = scratch()
    return tmp, dict(os.environ, TMPDIR=str(tmp))


def fake_ont(directory, describe_exit=0, describe=None):
    """An executable `ont` that logs its argv, answers describe as given and refuses any other verb."""
    log = directory / "calls.log"
    answer = directory / "describe.json"
    answer.write_text(json.dumps(describe if describe is not None else {"status": "ok", "schema": {"work": {"version": 30, "sha256": "0" * 64}}}))
    script = directory / "ont"
    script.write_text(f"""#!{sys.executable} -I
import json, sys
with open({str(log)!r}, "a") as f:
    f.write(json.dumps(sys.argv[1:]) + "\\n")
if sys.argv[-1] == "describe":
    sys.stdout.write(open({str(answer)!r}).read())
    sys.exit({describe_exit})
print(json.dumps({{"status": "refused", "code": "fake_refused"}}))
sys.exit(2)
""")
    script.chmod(0o755)
    return script, log


class QuestionSet(unittest.TestCase):
    maxDiff = None

    def test_r1_ten_cases_of_the_drill_with_no_private_text(self):
        # spec: specs/evals/questions.md#R1
        cases = json.loads(CASES.read_text())
        self.assertEqual([c["id"] for c in cases], ["q%02d" % i for i in range(1, 11)])
        self.assertEqual([c["case"] for c in cases], ["C1", "C2", "C3", "C4", "C5", "C6", "C7", "C8", "C10", "F11"])
        for c in cases:
            self.assertEqual(set(c), {"id", "case", "question", "args", "fn", "expect", "gap"}, c["id"])
            if c["fn"] is None:
                self.assertIsNone(c["args"], c["id"])
                self.assertIsNone(c["expect"], c["id"])
                self.assertTrue(isinstance(c["gap"], str) and c["gap"], c["id"])
                continue
            self.assertIsNone(c["gap"], c["id"])
            self.assertIsInstance(c["args"], dict, c["id"])
            fn = c["fn"]
            self.assertEqual(set(fn), {"kind", "description", "parameters", "returns", "sql", "answer_bytes"}, c["id"])
            self.assertEqual(fn["kind"], "sql")
            self.assertEqual(fn["answer_bytes"], 4096)
            self.assertEqual(fn["description"], f"Question set {c['id']} ({c['case']}): {c['question']}")
            self.assertEqual(set(fn["parameters"]), set(c["args"]), c["id"])
            for p in fn["parameters"].values():
                self.assertEqual(p, {"type": "string", "required": True})
            sql = fn["sql"]
            self.assertTrue(sql.startswith("SELECT "), c["id"])
            self.assertLessEqual(len(sql.encode()), 16384)
            self.assertIsNone(WORDS.search(sql), (c["id"], WORDS.search(sql)))
            self.assertNotIn(";", sql)
            for table in re.findall(r"(?i)\b(?:from|join)\s+(\S+)", sql):
                self.assertTrue(table.startswith(("object_", "link_", "(")), (c["id"], table))
            self.assertEqual(set(re.findall(r":([A-Za-z0-9_]+)", sql)), set(fn["parameters"]), c["id"])
        self.assertEqual([c["id"] for c in cases if c["fn"] is None], ["q06", "q08"])
        for path in (CASES, BASELINE, RUN, BUILD):
            self.assertIsNone(PRIVATE.search(path.read_text()), path)

    def test_r2_probe_adds_each_function_and_its_grant(self):
        # spec: specs/evals/questions.md#R2
        schema = json.loads(SCHEMA.read_text())
        names = ["question_q%02d" % i for i in (1, 2, 3, 4, 5, 7, 9, 10)]
        code, _, p = run("probe", "--schema", SCHEMA, "--version", schema["version"] + 1)
        self.assertEqual(code, 0, p.stderr)
        probe = json.loads(p.stdout)
        self.assertEqual(probe["version"], schema["version"] + 1)
        self.assertEqual(list(probe["functions"]), list(schema["functions"]) + names)
        cases = {"question_" + c["id"]: c["fn"] for c in json.loads(CASES.read_text()) if c["fn"]}
        for name in names:
            self.assertEqual(probe["functions"][name], cases[name])
        self.assertEqual([g.get("functions", []) for g in probe["grants"]],
                         [g.get("functions", []) + (names if g.get("role") == "lead" else []) for g in schema["grants"]])
        rest = lambda d: {k: v for k, v in d.items() if k not in ("version", "functions", "grants")}
        self.assertEqual(rest(probe), rest(schema))
        self.assertEqual([{k: v for k, v in g.items() if k != "functions"} for g in probe["grants"]],
                         [{k: v for k, v in g.items() if k != "functions"} for g in schema["grants"]])
        code, _, p = run("probe", "--schema", SCHEMA, "--version", 40, "--role", "measure")
        self.assertEqual(code, 0)
        self.assertEqual([g["functions"] for g in json.loads(p.stdout)["grants"] if g.get("role") == "measure"],
                         [["cost", "flow", "share", "sql_ci_flow", "sql_cost_by_role", "sql_merge_clearance", "sql_merge_flow", "sql_merge_queue", "sql_relevels", "sql_route_model", "sql_stop_disposition", "sql_unit_trace", "sql_units_owing_use", "sql_waste", "sql_work_brief"] + names])
        # A name already declared, and a role no grant has.
        d = scratch()
        (d / "probe.json").write_text(json.dumps(probe))
        code, lines, _ = run("probe", "--schema", d / "probe.json", "--version", 41)
        self.assertEqual((code, lines), (2, [{"status": "refused", "code": "function_name_taken", "name": "question_q01"}]))
        code, lines, _ = run("probe", "--schema", SCHEMA, "--version", 41, "--role", "nobody")
        self.assertEqual((code, lines), (2, [{"status": "refused", "code": "role_not_granted", "role": "nobody"}]))
        code, lines, _ = run("probe", "--schema", SCHEMA, "--version", "x")
        self.assertEqual((code, lines), (2, [{"status": "refused", "code": "invalid_argument", "field": "--version"}]))
        code, lines, _ = run("probe", "--schema", SCHEMA)
        self.assertEqual((code, lines), (2, [{"status": "refused", "code": "invalid_argument", "field": "--version"}]))

    def test_r2_refusals_before_any_scenario(self):
        # spec: specs/evals/questions.md#R2
        d = scratch()
        store = d / "store"
        store.mkdir()
        (d / "bad.json").write_text("[1]")

        def refused(args, code, ont=None, **members):
            tmp, env = private_tmp()
            ont, log = ont or fake_ont(scratch())
            got, lines, p = run("answer", *args, "--ont", ont, env=env)
            self.assertEqual((got, lines), (2, [dict(members, status="refused", code=code)]), p.stderr)
            self.assertNotIn("scenario", log.read_text() if log.exists() else "")
            self.assertEqual(list(tmp.iterdir()), [])
            return log

        refused(["--schema", SCHEMA], "invalid_argument", field="--sql-store")
        refused(["--sql-store", store], "invalid_argument", field="--schema")
        refused(["--sql-store", store, "--schema", SCHEMA, "--extra"], "invalid_argument", field="--extra")
        refused(["--sql-store", store, "--schema", SCHEMA, "--expect", "--expect"], "invalid_argument", field="--expect")
        refused(["--sql-store", store, "--schema", SCHEMA, "--cases", d / "absent.json"], "cases_unreadable", path=str(d / "absent.json"))
        refused(["--sql-store", store, "--schema", SCHEMA, "--cases", d / "bad.json"], "cases_unreadable", path=str(d / "bad.json"))
        log = refused(["--sql-store", store, "--schema", d / "absent.json"], "schema_unreadable", path=str(d / "absent.json"))
        self.assertFalse(log.exists())  # no call before the schema is read
        log = refused(["--sql-store", store, "--schema", SCHEMA], "store_not_found", path="x",
                      ont=fake_ont(scratch(), 2, {"status": "refused", "code": "store_not_found", "path": "x"}))
        self.assertEqual([json.loads(line)[-1] for line in log.read_text().splitlines()], ["describe"])
        refused(["--sql-store", store, "--schema", SCHEMA], "unknown_domain", domain="work",
                ont=fake_ont(scratch(), 0, {"status": "ok", "schema": {"other": {"version": 3, "sha256": "0" * 64}}}))
        # An exit other than 0 and 2 fails, and still removes the probe.
        tmp, env = private_tmp()
        ont, log = fake_ont(scratch(), 3)
        got, lines, _ = run("answer", "--sql-store", store, "--schema", SCHEMA, "--ont", ont, env=env)
        self.assertEqual((got, lines), (1, [{"status": "failed", "code": "ont_failed", "case": None, "exit": 3}]))
        # A refused scenario is the case's refusal; the probe is removed at the end.
        tmp, env = private_tmp()
        ont, log = fake_ont(scratch())
        got, lines, _ = run("answer", "--sql-store", store, "--schema", SCHEMA, "--ont", ont, env=env)
        self.assertEqual(got, 0)
        self.assertEqual([(x["id"], x["outcome"], x.get("refusal")) for x in lines[:-1]],
                         [(c["id"], "refused" if c["fn"] else "gap", "fake_refused" if c["fn"] else None) for c in json.loads(CASES.read_text())])
        self.assertEqual(lines[-1], {"status": "ok", "domain": "work", "schema": None, "answered": [], "count": 0, "cases": 10})
        self.assertEqual(list(tmp.iterdir()), [])
        calls = [json.loads(line) for line in log.read_text().splitlines()]
        self.assertEqual(calls, [["--sql-store", str(store), "describe"]] + [["--sql-store", str(store), "scenario"]] * 8)

    def test_r3_the_store_is_unchanged(self):
        # spec: specs/evals/questions.md#R3
        store = fixture(self)
        listing = lambda: sorted(p.name for p in store.iterdir() if not p.name.endswith(("-wal", "-shm")))
        digest = lambda: hashlib.sha256((store / "work.sqlite").read_bytes()).hexdigest()
        before = (listing(), digest())
        tmp, env = private_tmp()
        code, lines, p = run("answer", "--sql-store", store, "--schema", SCHEMA, "--ont", ONT, env=env)
        self.assertEqual(code, 0, p.stderr)
        self.assertEqual(lines[-1]["count"], 8)
        self.assertEqual((listing(), digest()), before)
        self.assertEqual(list(tmp.iterdir()), [])
        self.assertFalse([p for p in store.iterdir() if p.name.startswith(".scenario-")])

    def test_r3_r4_the_fixture_answers_every_baseline_case(self):
        # spec: specs/evals/questions.md#R3
        # spec: specs/evals/questions.md#R4
        # spec: specs/evals/questions.md#R6
        store = fixture(self)
        cases = json.loads(CASES.read_text())
        schema = json.loads(SCHEMA.read_text())
        code, lines, p = run("answer", "--sql-store", store, "--schema", SCHEMA, "--ont", ONT, "--expect")
        self.assertEqual(code, 0, p.stderr)
        self.assertEqual(len(lines), len(cases) + 1)
        for case, line in zip(cases, lines):
            if case["fn"] is None:
                self.assertEqual(line, {"id": case["id"], "case": case["case"], "outcome": "gap", "gap": case["gap"]})
                continue
            self.assertEqual(set(line), {"id", "case", "elapsed_ms", "outcome", "answer"}, line)
            self.assertEqual((line["id"], line["case"], line["outcome"]), (case["id"], case["case"], "answered"), line)
            self.assertEqual(line["answer"], case["expect"], case["id"])
            self.assertIsInstance(line["elapsed_ms"], int)
        last = lines[-1]
        self.assertEqual({k: v for k, v in last.items() if k != "schema"},
                         {"status": "ok", "domain": "work", "answered": json.loads(BASELINE.read_text())["answered"], "count": 8, "cases": 10})
        self.assertEqual(last["schema"]["version"], schema["version"] + 1)
        self.assertRegex(last["schema"]["sha256"], "^[0-9a-f]{64}$")
        out = scratch() / "answer.jsonl"
        out.write_text(p.stdout)
        code, lines, _ = run("gate", "--baseline", BASELINE, "--candidate", out)
        self.assertEqual((code, lines[-1]["status"]), (0, "ok"))

    def test_r4_a_changed_expectation_differs_and_the_gate_fails(self):
        # spec: specs/evals/questions.md#R4
        store = fixture(self)
        cases = json.loads(CASES.read_text())
        next(c for c in cases if c["id"] == "q02")["expect"]["without_lead"] = False
        d = scratch()
        (d / "cases.json").write_text(json.dumps(cases))
        code, lines, p = run("answer", "--sql-store", store, "--schema", SCHEMA, "--ont", ONT, "--expect", "--cases", d / "cases.json")
        self.assertEqual(code, 0, p.stderr)
        self.assertEqual({x["id"]: x["outcome"] for x in lines[:-1]},
                         {c["id"]: ("gap" if c["fn"] is None else "differs" if c["id"] == "q02" else "answered") for c in cases})
        self.assertIs(next(x for x in lines if x.get("id") == "q02")["answer"]["without_lead"], True)
        self.assertEqual(lines[-1]["count"], 7)
        (d / "answer.jsonl").write_text(p.stdout)
        code, lines, _ = run("gate", "--baseline", BASELINE, "--candidate", d / "answer.jsonl")
        self.assertEqual(code, 1)
        self.assertEqual(lines, [{"status": "failed", "code": "fewer_answered", "missing": ["q02"],
                                  "baseline": json.loads(BASELINE.read_text())["answered"],
                                  "answered": ["q01", "q03", "q04", "q05", "q07", "q09", "q10"]}])

    def test_r5_the_gate_fails_on_a_missing_id_only(self):
        # spec: specs/evals/questions.md#R5
        cases = json.loads(CASES.read_text())
        self.assertEqual(json.loads(BASELINE.read_text()), {"answered": [c["id"] for c in cases if c["fn"]]})
        d = scratch()
        def write(name, obj):
            (d / name).write_text(obj if isinstance(obj, str) else json.dumps(obj))
            return d / name
        base = write("b", {"answered": ["q01", "q02"]})
        more = write("more", {"answered": ["q06", "q02", "q01"]})
        fewer = write("fewer", {"answered": ["q02", "q06"]})
        lines = write("lines", '{"id": "q01"}\n{"status": "ok", "answered": ["q02", "q01"], "count": 2}\n')
        self.assertEqual(run("gate", "--baseline", base, "--candidate", more)[:2],
                         (0, [{"status": "ok", "baseline": ["q01", "q02"], "answered": ["q06", "q02", "q01"]}]))
        self.assertEqual(run("gate", "--baseline", base, "--candidate", lines)[:2],
                         (0, [{"status": "ok", "baseline": ["q01", "q02"], "answered": ["q02", "q01"]}]))
        self.assertEqual(run("gate", "--baseline", base, "--candidate", fewer)[:2],
                         (1, [{"status": "failed", "code": "fewer_answered", "missing": ["q01"], "baseline": ["q01", "q02"], "answered": ["q02", "q06"]}]))
        bad = write("bad", "not json\n")
        self.assertEqual(run("gate", "--baseline", base, "--candidate", bad)[:2],
                         (2, [{"status": "refused", "code": "result_unreadable", "field": "--candidate"}]))
        self.assertEqual(run("gate", "--baseline", d / "absent", "--candidate", base)[:2],
                         (2, [{"status": "refused", "code": "result_unreadable", "field": "--baseline"}]))
        self.assertEqual(run("gate", "--baseline", base)[:2], (2, [{"status": "refused", "code": "invalid_argument", "field": "--candidate"}]))

    def test_r6_build_refuses_an_existing_out(self):
        # spec: specs/evals/questions.md#R6
        d = scratch()
        (d / "dir").mkdir()
        (d / "link").symlink_to(d / "absent")
        build = lambda *args: subprocess.run([sys.executable, "-I", "-B", str(BUILD), *map(str, args)], text=True, capture_output=True, timeout=60)
        for out in (d / "dir", d / "link"):
            p = build("--ont", "/bin/false", "--schema", SCHEMA, "--out", out)
            self.assertEqual((p.returncode, json.loads(p.stdout)), (2, {"status": "refused", "code": "out_exists", "field": "--out"}))
        self.assertEqual(list((d / "dir").iterdir()), [])
        self.assertFalse((d / "absent").exists())
        p = build("--ont", "/bin/false", "--schema", d / "absent.json", "--out", d / "new")
        self.assertEqual((p.returncode, json.loads(p.stdout)), (2, {"status": "refused", "code": "schema_unreadable", "field": "--schema"}))
        self.assertFalse((d / "new").exists())
        p = build("--ont", "/bin/false", "--schema", SCHEMA, "--out", d / "new", "--now", "1")
        self.assertEqual((p.returncode, json.loads(p.stdout)), (2, {"status": "refused", "code": "invalid_argument", "field": "--now"}))
        p = build("--ont", "/bin/false", "--out", d / "new")
        self.assertEqual((p.returncode, json.loads(p.stdout)), (2, {"status": "refused", "code": "invalid_argument", "field": "--schema"}))
        self.assertFalse((d / "new").exists())

    def test_r8_every_requirement_names_a_test_and_every_test_a_requirement(self):
        # spec: specs/evals/questions.md#R7
        # spec: specs/evals/questions.md#R8
        source = Path(__file__).read_text()
        tests = re.findall(r"^    def (test_\w+)\(self\):\n((?:        .*\n|\n)*)", source, re.M)
        reqs = [(r, " ".join(b.split())) for r, b in re.findall(r"^- (R[0-9]+): (.*(?:\n  .*)*)", SPEC.read_text(), re.M)]
        self.assertEqual([r for r, _ in reqs], ["R%d" % i for i in range(1, 9)])
        named_by = lambda body: set(re.findall(r"`(test_\w+)`", body.rpartition(" Tests: ")[2]))
        names = {name for name, _ in tests}
        for rid, body in reqs:
            self.assertTrue(named_by(body), rid)
            self.assertLessEqual(named_by(body), names, rid)
        self.assertEqual(set().union(*(named_by(b) for _, b in reqs)), names)
        for name, body in tests:
            cited = re.findall(r"# spec: specs/evals/questions\.md#(R[0-9]+)$", body, re.M)
            self.assertTrue(cited, name)
            for rid in cited:
                self.assertIn(name, named_by(dict(reqs)[rid]), (name, rid))
        # R7: `./check` runs this file after it has chosen the engine, under CI with sudo.
        check = (ROOT / "check").read_text()
        self.assertRegex(check, r'(?m)^after_build="[^"]* test_question_set\.py"$')
        self.assertEqual(check.count("unittest discover -s ci -p 'test_question_set.py'"), 2)
        self.assertLess(check.index("bash ontology/rehearsal.sh"), check.index("# The question set (specs/evals/questions.md R7)"))
        self.assertIn("\n## The question set\n", README.read_text())
        component = {c["name"]: c for c in json.loads((ROOT / "map.json").read_text())["components"]}["evals"]
        self.assertIn("specs/evals/questions.md", component["spec"])
        self.assertIn("ci/test_question_set.py", component["tests"])


if __name__ == "__main__":
    unittest.main()
