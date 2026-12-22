"""ontology/try over a fake docker and a fake engine: what it asks, what it prints, and that the copy is always dropped.
Run: python3 -I -B -m unittest discover -s ci -p 'test_ontology_try.py'
"""
import fcntl
import hashlib
import importlib.machinery
import importlib.util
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
CHECK = REPO / "ci" / "check-ontology-pr.py"
STORED = "stored-value"  # it stands in every key, row, parameter and error text; no output may hold it

DOCKER = r'''#!/usr/bin/env -S python3 -E -S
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
    if case.get("log") != "absent":
        print("COPY work.action_log (seq, action_type, actor, parameters, outcome) FROM stdin;")
        for row in case["submissions"]:
            print("\t".join(row).replace("\n", "\\n"))
        if case.get("log") != "cut":
            print("\\.")
elif "SELECT sequence FROM" in text:
    print("2")
elif "encode(bytes" in text:
    raw = (here / ("base.json" if side == "base" or case.get("not_installed") else "installed")).read_bytes()
    import hashlib; print(raw.hex() + "|" + hashlib.sha256(raw).hexdigest())
elif "json_object_agg" in text:
    print(json.dumps({view: columns for view, (_, columns, _) in case[side]["views"].items()} or None))
elif "hashtextextended" in text:
    for view, (count, _, digests) in case[side]["views"].items():
        print(json.dumps([view, count, digests]))
elif "ORDER BY _sequence DESC" in text:
    print(json.dumps(["unit", "stored-value-1"])); print(json.dumps(["unit", "stored-value-2"]))
'''

ONT = r'''#!/usr/bin/env -S python3 -E -S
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
    answer = {"status": "ok", "changes": case["plan"], "to": {"sha256": hashlib.sha256(raw).hexdigest()}}
    if case.get("edited"):  # somebody saves the file while the trial runs
        (here / "candidate.json").write_bytes(raw + b" ")
elif command[:2] == ["schema", "install"]:
    (here / "installed").write_bytes(Path(command[2]).read_bytes()); answer = case.get("install", {"status": "ok"})
else:
    name = " ".join(command) if command[0] != "render" else "render " + body["view"]
    answer = case[side].get(name + " " + body.get("action_type", ""), case[side].get(name))
    if isinstance(answer, list):  # one answer for each call, in the order of the calls
        asked = [json.loads(line) for line in (here / "log").read_text().splitlines()]
        answer = answer[sum(a[:2] == ["ont", side] and a[2].startswith(" ".join(command) + " ") for a in asked) - 1]
if answer.get("status") == "broken":
    print("store_failure@src/x.rs:1 stored-value", file=sys.stderr); sys.exit(1)
if "raw" in answer:
    print(answer["raw"]); sys.exit(0)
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


def refused(code):
    return {"status": "refused", "code": code}


def rows(*states):
    return {"answer": [{"key": STORED, "state": state} for state in states], "elapsed_ms": 5}


def verdict(valid, *codes, passed=("known",), **more):
    criteria = [{"code": c, "message": STORED, "passed": c in passed} for c in (*passed, *codes)]
    return {"result": {"valid": valid, "edits": [{"id": STORED}], "criteria": criteria, **more}}


def view(count=3, digests=("1", "2"), columns=(("_key", "text"), ("state", "text"))):
    return [count, columns, digests]


def side(**changed):
    return {"fn sql_a": rows("open", "done"), "fn sql_b": rows("open"), "render units": {"markdown": "<!-- ont:render units -->\n" + STORED, "rows": 1},
            "action validate": verdict(True), "views": {"object_unit": view()}, **{k.replace("__", " "): v for k, v in changed.items()}}


def load():
    """The program as a module: its comparison alone, without a copy."""
    loader = importlib.machinery.SourceFileLoader("ontology_try", str(TRY))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader("ontology_try", loader))
    loader.exec_module(module)
    return module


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

    def prepare(self, base=None, candidate=None, functions=("sql_a", "sql_b"), change=lambda schema: None, **case):
        actor = json.dumps({"role": "lead"})
        parameters = json.dumps({"text": STORED})
        case.setdefault("submissions", [["1", "add_unit", actor, parameters, "applied"], ["7", "add_unit", actor, parameters, "applied"],
                                        ["3", "gone_action", actor, parameters, "refused"]])
        (self.root / "case.json").write_text(json.dumps({"plan": [], "base": base or side(), "candidate": candidate or side(), **case}))
        (self.root / "base.json").write_text(json.dumps(schema(1, "sql_a", "sql_b")))
        self.candidate = self.root / "candidate.json"
        changed = schema(2, *functions)
        change(changed)
        self.candidate.write_text(json.dumps(changed))
        for name in ("log", "installed"):
            (self.root / name).unlink(missing_ok=True)

    def both(self, **answers):
        """A trial whose two sides give the same answers."""
        self.prepare(base=side(**answers), candidate=side(**answers))
        return self.trial()

    def submissions(self, *found):
        actor, parameters = json.dumps({"role": "lead"}), json.dumps({"text": STORED})
        return [[str(seq), action, actor, parameters, outcome] for seq, (action, outcome) in enumerate(found, 1)]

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
        self.assertNotIn("on both sides", out)
        self.assertIn("| action | drop_unit | not tried: no submission in the log |", out)
        self.assertIn("| action | gone_action | not tried: not in the installed schema |", out)
        self.assertIn("| function | cost | not tried: a program, not SQL |", out)
        self.assertEqual(out.splitlines()[-1], "ontology-try: complete; candidate work@2 sha256 %s; rows 10; plan changes 0; differences 0; errors 0"
                         % hashlib.sha256(self.candidate.read_bytes()).hexdigest())

    def test_the_check_of_the_pull_request_accepts_the_output_as_it_is(self):
        def check(body):
            return subprocess.run([sys.executable, "-I", "-B", str(CHECK), "--pr-body-env", "BODY", "--schema", str(self.candidate)],
                                  env={**self.env, "BODY": body}, capture_output=True, text=True).stdout
        self.prepare()
        self.assertEqual(check(self.trial()[1]), "ontology-pr: ok\n")
        self.assertIn("trial_incomplete", check(self.trial("--limit", "0")[1]))
        self.assertIn("candidate_errors", check(self.both(render__units={"status": "broken"})[1]))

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
                     candidate=side(fn__sql_a=rows("open", "changed"), fn__sql_c=rows(), action__validate=verdict(False, "too_late"),
                                    views={"object_unit": view(digests=("1", "9"))}))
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

    def test_a_failure_on_both_sides_is_an_error_and_never_the_same(self):
        broken = {"status": "broken"}
        code, out, _ = self.both(fn__sql_a=refused("function_sql_refused"), render__units=broken, action__validate=broken)
        self.assertEqual(code, 1, out)
        for row in ("| function | sql_a | error function_sql_refused on both sides | function_sql_refused; 0 rows",
                    "| view | units | error store_failure@src/x.rs:1 on both sides |",
                    "| action | add_unit | error store_failure@src/x.rs:1 on both sides |"):
            self.assertIn(row, out)
        self.assertNotIn("submissions of", out)
        self.assertRegex(out.splitlines()[-1], r"differences 0; errors 3$")

    def test_one_failed_call_among_answered_ones_is_an_error(self):
        code, out, _ = self.both(fn__sql_a=[rows("open"), refused("function_timeout")])
        self.assertIn("| function | sql_a | error function_timeout on both sides |", out)
        self.assertEqual((code, out.splitlines()[-1][-8:]), (1, "errors 1"))

    def test_a_refusal_for_a_limit_or_an_unknown_reason_is_an_error(self):
        code, out, _ = self.both(fn__sql_a=refused("store_busy"), fn__sql_b=refused("a_code_of_tomorrow"),
                                 render__units=refused("result_too_large"), action__validate=refused("snapshot_too_large"))
        for name in ("store_busy", "a_code_of_tomorrow", "result_too_large", "snapshot_too_large"):
            self.assertIn("| error %s on both sides |" % name, out)
        self.assertEqual((code, out.splitlines()[-1][-8:]), (1, "errors 4"))

    def test_a_failure_of_the_installed_schema_alone_is_a_difference(self):
        self.prepare(base=side(action__validate={"status": "broken"}), candidate=side(action__validate=verdict(True)))
        code, out, _ = self.trial()
        self.assertIn("| action | add_unit | another verdict | error store_failure@src/x.rs:1 | valid |", out)
        self.assertRegex(out.splitlines()[-1], r"differences 1; errors 0$")

    def test_an_answer_that_cannot_be_read_is_an_error(self):
        code, out, _ = self.both(fn__sql_a=[{"raw": ""}, rows("open")], fn__sql_b=[rows("open"), {"raw": "[]"}],
                                 render__units={"raw": "stored-value"}, action__validate={"raw": '{"status": "ok"}'})
        self.assertEqual(out.count("| error unreadable_answer on both sides |"), 4, out)
        self.assertEqual((code, out.splitlines()[-1][-8:]), (1, "errors 4"))

    def test_a_view_that_its_limit_cuts_is_not_the_same(self):
        cut = {"markdown": "<!-- ont:render units -->\n" + STORED + "\n(+9 more; limit 1)", "rows": 1, "truncated": True}
        code, out, _ = self.both(render__units=cut)
        self.assertIn("| view | units | no difference in the rows shown, its limit cuts the rest | 1 rows", out)
        self.assertRegex(out.splitlines()[-1], r"^ontology-try: complete; .* differences 0; errors 0$")
        self.assertEqual(code, 0)

    def test_nothing_to_compare_is_not_the_same(self):
        nothing = {"answer": None, "elapsed_ms": 5}
        _, out, _ = self.both(fn__sql_a=rows(), fn__sql_b=nothing, render__units={"markdown": "", "rows": 0},
                              views={"object_unit": view(count=0), "link_unit_wave": view(count=0)})
        for name in ("function | sql_a", "function | sql_b", "view | units", "sql view | link_unit_wave object_unit"):
            self.assertIn("| %s | no rows on both sides |" % name, out)
        self.assertNotIn("| sql view | 0 others", out)
        _, out, _ = self.both(fn__sql_a=refused("not_granted"), fn__sql_b=[rows("open"), refused("invalid_parameter")],
                              action__validate=refused("revision_conflict"))  # the object it would create is there already
        self.assertIn("| action | 1 submissions of 1 types | refused on both sides | 1 revision_conflict |", out)
        self.assertNotIn("types | same", out)
        self.assertIn("| function | sql_a | refused on both sides | not_granted; 0 rows", out)
        self.assertIn("| function | sql_b | 1 of 2 calls refused on both sides | invalid_parameter; 1 rows", out)
        self.assertRegex(out.splitlines()[-1], r"differences 0; errors 0$")

    def test_the_time_limit_names_every_submission_left_out(self):
        self.prepare(submissions=self.submissions(("add_unit", "refused"), ("add_unit", "applied"), ("add_unit", "applied"), ("drop_unit", "applied")))
        code, out, err = self.trial("--limit", "0", "--samples", "2")
        self.assertIn("| action | add_unit applied 2, add_unit refused 1, drop_unit applied 1 | not tried: no time left |", out)
        self.assertNotIn("submissions of", out)
        self.assertNotIn("no submission in the log", out)
        self.assertRegex(out.splitlines()[-1], r"^ontology-try: incomplete; .* errors 0$")
        self.assertEqual((code, err), (2, ""))

    def test_a_submission_left_out_is_named_when_another_of_its_type_ran(self):
        program = load()
        answered = {"asked": "", "code": None, "error": None, "answer": verdict(True), "ms": 1}
        samples = [("add_unit", "applied", "lead", {}), ("add_unit", "refused", "lead", {}), ("drop_unit", "refused", "lead", {})]
        side_of = lambda done: ({}, [answered] * done, {"object_unit": (3, {"_key": ("text", "1")})})
        for base, candidate in ((1, 1), (2, 1)):  # the limit stops either side
            rows, differences, errors, left_out = program.compare(schema(1), schema(2), side_of(base), side_of(candidate), samples)
            self.assertIn(("action", "add_unit refused 1, drop_unit refused 1", "not tried: no time left", "", ""), rows)
            self.assertIn(("action", "1 submissions of 1 types", "same", "1 valid", ""), rows)
            self.assertEqual((differences, errors, left_out), (0, 0, 2))

    def test_a_column_that_comes_goes_or_changes_its_type_is_a_difference(self):
        key, state, added = ("_key", "text"), ("state", "text"), ("added", "text")
        changed = {"object_a": ((key, state, added), ("1", "2", "3"), "columns +added"), "object_b": ((key,), ("1",), "columns -state"),
                   "link_c": ((key, added), ("1", "2"), "columns +added -state"),
                   "link_d": ((key, ("state", "bigint")), ("1", "2"), "other type in state")}
        self.prepare(base=side(views={name: view() for name in changed}),
                     candidate=side(views={"object_new": view(), **{name: view(3, digests, columns) for name, (columns, digests, _) in changed.items()}}))
        _, out, _ = self.trial()
        for name, (*_, result) in changed.items():
            self.assertIn("| sql view | %s | %s | 3 rows | 3 rows |" % (name, result), out)
        self.assertIn("| sql view | object_new | new |  | 3 rows |", out)
        self.assertNotIn("others | same", out)
        self.assertRegex(out.splitlines()[-1], r"differences 5; errors 0$")

    def test_a_value_is_digested_with_the_key_of_its_row(self):
        self.prepare()
        self.trial()
        digests = [text for _, _, text in self.log() if "SELECT json_build_array('object_unit', count(*)" in text]
        self.assertEqual(len(digests), 2)
        for text in digests:  # two rows that swap their values are not the same
            self.assertIn('hashtextextended("state"::text, hashtextextended("_key"::text, 0))', text)

    def test_calls_with_other_parameters_are_not_compared(self):
        def new_parameter(changed):
            changed["functions"]["sql_a"] = {"kind": "sql", "parameters": {"unit": {"type": "string", "required": True}, "state": {"type": "string", "required": True}}}
        self.prepare(change=new_parameter)
        _, out, _ = self.trial()
        self.assertIn("| function | sql_a | asked with other parameters or another role |", out)
        self.assertIn("| function | sql_b | same |", out)
        self.assertRegex(out.splitlines()[-1], r"differences 1; errors 0$")

    def test_a_changed_action_is_not_folded_into_the_same(self):
        self.prepare(change=lambda changed: changed["action_types"].update(add_unit={"rules": []}))
        _, out, _ = self.trial()
        self.assertIn("| action | add_unit | its definition differs; same verdict, criteria and edited objects, written values are not compared |", out)
        self.assertNotIn("submissions of", out)

    def test_a_criterion_that_went_or_was_not_evaluated_is_a_difference(self):
        self.prepare(candidate=side(action__validate=verdict(True, passed=())))
        self.assertIn("| action | add_unit | other criteria | valid | valid |", self.trial()[1])
        stale = verdict(False, preconditions=[{"code": "rule_value_stale", "passed": False}])
        self.prepare(base=side(action__validate=verdict(False)), candidate=side(action__validate=stale))
        self.assertIn("| action | add_unit | another verdict | refused | refused rule_value_stale |", self.trial()[1])

    def test_a_new_function_that_is_refused_says_so(self):
        self.prepare(functions=("sql_a", "sql_b", "sql_c"), candidate=side(fn__sql_c=refused("not_granted")))
        self.assertIn("| function | sql_c | new, refused not_granted |", self.trial()[1])

    def test_the_file_is_read_once(self):
        self.prepare(edited=True)
        tried = hashlib.sha256(self.candidate.read_bytes()).hexdigest()
        code, out, err = self.trial()
        self.assertEqual((code, err), (0, ""), out)
        self.assertIn("sha256 %s; rows" % tried, out.splitlines()[-1])

    def test_a_candidate_that_was_not_installed_ends_the_trial(self):
        self.prepare(not_installed=True)
        code, out, err = self.trial()
        self.assertEqual((code, err), (2, "ontology-try: stopped at install: another_schema_is_installed\n"), out)

    def test_a_dump_without_its_whole_log_ends_the_trial(self):
        for log in ("absent", "cut"):
            with self.subTest(log=log):
                self.prepare(log=log)
                self.assertEqual(self.trial()[::2], (2, "ontology-try: stopped at read_action_log: data_is_cut\n"))
                self.assert_dropped()

    def test_a_copy_without_views_ends_the_trial(self):
        self.prepare(base=side(views={}), candidate=side(views={}))
        self.assertEqual(self.trial()[::2], (2, "ontology-try: stopped at sql_views: no_view\n"))

    def test_no_submission_is_asked_for_by_mistake(self):
        self.prepare()
        for options in (("--samples", "0"), ("--samples", "-1"), ("--limit", "-1")):
            code, out, err = self.trial(*options)
            self.assertEqual((code, out), (2, ""), err)
        self.assertEqual(self.log(), [])

    def test_little_free_space_ends_the_trial_before_it_starts(self):
        self.program.write_text(self.program.read_text().replace("MIN_FREE_BYTES = 0", "MIN_FREE_BYTES = 10**30"))
        self.prepare()
        self.assertEqual(self.trial()[::2], (2, "ontology-try: stopped at start: less_than_10_GiB_free\n"))
        self.assertEqual(self.log(), [])

    def test_the_copy_is_dropped_after_a_failure_at_every_step(self):
        for fail in ("CREATE DATABASE", "-l", "--section=data", "-t history", "ANALYZE", "encode(bytes", "hashtextextended", "TRUNCATE"):
            with self.subTest(fail=fail):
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
