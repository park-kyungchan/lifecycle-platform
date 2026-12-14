"""Tests of the drill, evals/drill/run: the request it gives `ap run` and the record it reads from a session record.

`ap` is a fake on PATH that saves the request it read, writes the stage's files from the test's fixture (an answer,
a stream, a run record and a session record in the launch's home) and prints the record; nothing of the host is
read or written. Every file is under one temporary directory that the test removes.
Run (by `check`): python3 -I -B -m unittest discover -s ci -p 'test_drill.py'
"""
import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
RUN = ROOT / "evals" / "drill" / "run"
SESSION = "11111111-2222-4333-8444-555555555555"

FAKE_AP = r'''#!/usr/bin/env python3
import json, os, shutil, sys
fixture = os.environ["FAKE_FIXTURE"]
raw = sys.stdin.read()
open(os.path.join(fixture, "request.json"), "w").write(raw)
if sys.argv[1:] != ["run"]:
    sys.exit(9)
if os.path.exists(os.path.join(fixture, "refuse")):
    sys.stderr.write(open(os.path.join(fixture, "refuse")).read())
    sys.exit(2)
req = json.loads(raw)
session = "%s"
home = os.path.join(req["account"], "homes", session)
project = os.path.join(home, "projects", "-drill-cwd")
os.makedirs(project)
shutil.copy(os.path.join(fixture, "session.jsonl"), os.path.join(project, session + ".jsonl"))
shutil.copy(os.path.join(fixture, "answer.md"), req["out"])
open(req["out"] + ".stream.jsonl", "w").write(json.dumps({"type": "system", "subtype": "init", "session_id": session}) + "\n")
record = {"role": req["role"], "session": session, "home": home, "state": "ok",
          "start": "2026-12-14T10:00:00Z", "end": "2026-12-14T10:05:00Z"}
open(req["out"] + ".run.json", "w").write(json.dumps(record))
print(json.dumps(record))
''' % SESSION


def assistant(ts, mid, blocks, inp=100, read=1000, write=10):
    return {"type": "assistant", "timestamp": ts, "sessionId": SESSION,
            "message": {"id": mid, "role": "assistant", "content": blocks,
                        "usage": {"input_tokens": inp, "output_tokens": 7, "cache_read_input_tokens": read,
                                  "cache_creation_input_tokens": write}}}


def bash(tid, command):
    return {"type": "tool_use", "id": tid, "name": "Bash", "input": {"command": command}}


def result(ts, tid, text):
    return {"type": "user", "timestamp": ts, "sessionId": SESSION,
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tid, "content": text}]}}


def drill_session():
    """Q1: a function, then a pipe into jq; Q2: a view, a loop over `ont`, then `ap status`; Q3: a marker and no
    call. Before Q1 one call that counts for no question."""
    return [
        {"type": "user", "timestamp": "2026-12-14T10:00:00.000Z", "sessionId": SESSION,
         "message": {"role": "user", "content": "the prompt"}},
        assistant("2026-12-14T10:00:01.000Z", "m0", [bash("t0", "ont help")], inp=1, read=2, write=3),
        result("2026-12-14T10:00:02.000Z", "t0", "{}"),
        assistant("2026-12-14T10:00:05.000Z", "m1", [{"type": "thinking", "thinking": "x"}]),
        assistant("2026-12-14T10:00:05.500Z", "m1", [bash("t1", ": Q1")]),
        result("2026-12-14T10:00:06.000Z", "t1", ""),
        assistant("2026-12-14T10:00:07.000Z", "m2", [bash("t2", "ont fn next_owed <<< '{}'")]),
        result("2026-12-14T10:00:08.000Z", "t2", "{\"status\":\"ok\",\"secret_row\":\"PRIVATE-ROW-TEXT\"}"),
        assistant("2026-12-14T10:00:09.000Z", "m3",
                  [bash("t3", "ont search <<< '{\"object_type\":\"unit\"}' | jq -r '.rows[].key'")]),
        result("2026-12-14T10:00:10.000Z", "t3", "a\nb"),
        assistant("2026-12-14T10:00:20.000Z", "m4", [bash("t4", ": Q2")], inp=5, read=50, write=0),
        result("2026-12-14T10:00:20.500Z", "t4", ""),
        assistant("2026-12-14T10:00:21.000Z", "m5", [bash("t5", "ont render <<< '{\"view\":\"queue_board\"}'")]),
        result("2026-12-14T10:00:22.000Z", "t5", "{}"),
        assistant("2026-12-14T10:00:23.000Z", "m6",
                  [bash("t6", "for k in a b; do ont get <<< \"{\\\"id\\\":\\\"$k\\\"}\"; done")]),
        result("2026-12-14T10:00:24.000Z", "t6", "{}"),
        assistant("2026-12-14T10:00:25.000Z", "m7", [{"type": "tool_use", "id": "t7", "name": "Read",
                                                      "input": {"file_path": "/x"}}]),
        result("2026-12-14T10:00:26.000Z", "t7", "nope"),
        assistant("2026-12-14T10:00:30.000Z", "m8", [bash("t8", "ap status --sql-brief")]),
        result("2026-12-14T10:00:31.000Z", "t8", "{}"),
        assistant("2026-12-14T10:00:40.000Z", "m9", [bash("t9", ": Q3")], inp=1, read=1, write=1),
        result("2026-12-14T10:00:41.000Z", "t9", ""),
        assistant("2026-12-14T10:00:50.000Z", "m10", [{"type": "text", "text": "Q1 | answered | ..."}],
                  inp=2, read=2, write=2),
    ]


ANSWER = """Some words before.

Q1 | answered | unit drill-a is next, owed review
Q2 | answered | **3** units held
Q3 | unanswered | no object holds the credit pool
"""


class Drill(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="drill-test-"))
        self.bin = self.tmp / "bin"
        self.fixture = self.tmp / "fixture"
        self.account = self.tmp / "account"
        self.store = self.tmp / "store"
        for d in (self.bin, self.fixture, self.account, self.store):
            d.mkdir()
        fake = self.bin / "ap"
        fake.write_text(FAKE_AP)
        fake.chmod(0o755)
        self.questions = self.tmp / "questions.txt"
        self.questions.write_text("What is next?\n\nHow many units are held?\nWhat does the credit pool hold?\n")
        self.out = self.tmp / "drill"
        self.write_fixture(drill_session(), ANSWER)

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def write_fixture(self, lines, answer):
        (self.fixture / "session.jsonl").write_text("".join(json.dumps(o) + "\n" for o in lines))
        (self.fixture / "answer.md").write_text(answer)

    def run_drill(self, *extra, out=None):
        argv = ["--questions", str(self.questions), "--out", str(out or self.out), "--store-dir", str(self.store),
                "--account", str(self.account)] + list(extra)
        env = {"PATH": "%s:%s" % (self.bin, os.environ.get("PATH", "/usr/bin:/bin")),
               "FAKE_FIXTURE": str(self.fixture)}
        return subprocess.run([str(RUN)] + argv, capture_output=True, text=True, env=env, timeout=60)

    def record(self):
        return json.loads((self.out / "record.json").read_text())

    def request(self):
        return json.loads((self.fixture / "request.json").read_text())

    def test_executable(self):
        self.assertTrue(os.access(RUN, os.X_OK))

    def test_request_is_a_read_only_reviewer_with_the_store(self):
        done = self.run_drill("--model", "sonnet")
        self.assertEqual(done.returncode, 0, done.stderr)
        req = self.request()
        out = os.path.realpath(self.out)
        self.assertEqual(req["role"], "reviewer")
        self.assertEqual(req["runtime"], "claude")
        self.assertEqual(req["permission_mode"], "auto")
        self.assertEqual(req["model"], "sonnet")
        self.assertEqual(req["account"], str(self.account))
        self.assertEqual(req["limits"], {"scratch": out + "/scratch", "read_only": [str(self.store)]})
        self.assertEqual(req["cwd"], out + "/cwd")
        self.assertEqual(os.listdir(req["cwd"]), [])
        self.assertEqual(req["prompt"], out + "/prompt.md")
        self.assertEqual(req["out"], out + "/answer.md")
        self.assertNotIn("write", req["limits"])
        self.assertNotIn("over", req["limits"])
        for member in ("unit", "intent", "close", "env", "expect", "resume", "next_accounts"):
            self.assertNotIn(member, req)

    def test_default_model_is_opus(self):
        self.assertEqual(self.run_drill().returncode, 0)
        self.assertEqual(self.request()["model"], "opus")

    def test_prompt_numbers_the_questions_and_names_no_path(self):
        self.assertEqual(self.run_drill().returncode, 0)
        prompt = (self.out / "prompt.md").read_text()
        self.assertIn("1. What is next?\n2. How many units are held?\n3. What does the credit pool hold?\n", prompt)
        self.assertIn("`ap status`", prompt)
        self.assertIn("read verbs of `ont`", prompt)
        self.assertIn("`: Q<n>`", prompt)
        self.assertIn("`Q<n> | answered | <the answer in one line>`", prompt)
        self.assertIn("`Q<n> | unanswered |", prompt)
        self.assertNotIn("/", prompt.replace("`: Q<n>`", ""), "a path in the prompt")
        self.assertNotIn("answer.md", prompt)

    def test_record_counts_each_question(self):
        done = self.run_drill()
        self.assertEqual(done.returncode, 0, done.stderr)
        rec = self.record()
        self.assertEqual(set(rec), {"session", "start", "end", "questions", "invalid"})
        self.assertEqual(rec["session"], SESSION)
        self.assertEqual((rec["start"], rec["end"]), ("2026-12-14T10:00:00Z", "2026-12-14T10:05:00Z"))
        self.assertIsNone(rec["invalid"])
        q1, q2, q3 = rec["questions"]
        self.assertEqual([q["n"] for q in rec["questions"]], [1, 2, 3])
        # Q1: marker at 10:00:05.5, next marker at 10:00:20; two calls; one pipe into jq.
        self.assertEqual((q1["calls"], q1["seconds"], q1["manual_joins"]), (2, 14.5, 1))
        self.assertEqual(q1["first_tried"], "function:next_owed")
        self.assertEqual(q1["context_tokens"], 3 * 1110)  # m1 (holds the marker), m2, m3; m0 counts nowhere
        # Q2: a view first; a loop over ont; the Read and ap status count as calls.
        self.assertEqual((q2["calls"], q2["seconds"], q2["manual_joins"]), (4, 20.0, 1))
        self.assertEqual(q2["first_tried"], "view:queue_board")
        self.assertEqual(q2["context_tokens"], 55 + 4 * 1110)
        # Q3: no call; its span runs to the session's last line.
        self.assertEqual((q3["calls"], q3["seconds"], q3["manual_joins"], q3["first_tried"]), (0, 10.0, 0, None))
        self.assertEqual(q3["context_tokens"], 3 + 6)
        self.assertEqual([q["answered"] for q in rec["questions"]], [True, True, False])
        self.assertEqual([q["matches_key"] for q in rec["questions"]], [None, None, None])
        self.assertEqual(q1["answer"], "unit drill-a is next, owed review")

    def test_record_holds_no_command_or_tool_output(self):
        self.assertEqual(self.run_drill().returncode, 0)
        for name in ("record.json", "record.md"):
            text = (self.out / name).read_text()
            for word in ("PRIVATE-ROW-TEXT", "jq -r", "sql-brief", "Some words before", "the prompt"):
                self.assertNotIn(word, text, name)

    def test_record_md_is_the_table(self):
        self.assertEqual(self.run_drill().returncode, 0)
        md = (self.out / "record.md").read_text()
        self.assertIn("| Q | answered | matches key | calls | seconds | context tokens | manual joins | first tried |",
                      md)
        self.assertIn("| 1 | yes | - | 2 | 14.5 | 3330 | 1 | function:next_owed |", md)
        self.assertIn("- session: " + SESSION, md)

    def test_key_matches_the_one_line_answer(self):
        key = self.tmp / "key.txt"
        key.write_text("Q1 expect: drill-a\nQ2 expect: ^7 units\n")
        self.assertEqual(self.run_drill("--key", str(key)).returncode, 0)
        self.assertEqual([q["matches_key"] for q in self.record()["questions"]], [True, False, None])

    def test_bad_key_is_usage(self):
        key = self.tmp / "key.txt"
        key.write_text("Q1 expect: (\n")
        done = self.run_drill("--key", str(key))
        self.assertEqual(done.returncode, 2)
        self.assertEqual(json.loads(done.stderr)["error"]["code"], "key_line")
        self.assertFalse((self.fixture / "request.json").exists())

    def test_store_not_found_everywhere_is_invalid(self):
        lines = drill_session()
        for o in lines:
            if o["type"] == "user" and isinstance(o["message"]["content"], list):
                o["message"]["content"][0]["content"] = '{"status":"refused","code":"store_not_found"}'
        self.write_fixture(lines, ANSWER)
        self.assertEqual(self.run_drill().returncode, 0)
        rec = self.record()
        self.assertEqual(rec["invalid"], "store_not_found")
        self.assertEqual(len(rec["questions"]), 3)

    def test_no_marker_is_invalid(self):
        lines = [o for o in drill_session() if not (o["type"] == "assistant" and any(
            b.get("input", {}).get("command", "").startswith(": Q") for b in o["message"]["content"]))]
        self.write_fixture(lines, ANSWER)
        self.assertEqual(self.run_drill().returncode, 0)
        rec = self.record()
        self.assertEqual(rec["invalid"], "no_marker")
        self.assertEqual([q["calls"] for q in rec["questions"]], [0, 0, 0])

    def test_refusal_is_passed_on(self):
        error = '{"error":{"code":"invalid_input","field":"limits","detail":null}}\n'
        (self.fixture / "refuse").write_text(error)
        done = self.run_drill()
        self.assertEqual(done.returncode, 2)
        self.assertEqual(done.stderr, error)
        self.assertFalse((self.out / "record.json").exists())

    def test_usage(self):
        env = {"PATH": "%s:/usr/bin:/bin" % self.bin, "FAKE_FIXTURE": str(self.fixture)}
        for argv in ([], ["--out", str(self.out)], ["--questions", str(self.questions)],
                     ["--questions", str(self.questions), "--out", str(self.out), "--bypass"]):
            done = subprocess.run([str(RUN)] + argv, capture_output=True, text=True, env=env, timeout=60)
            self.assertEqual(done.returncode, 2, argv)
            self.assertEqual(json.loads(done.stderr)["error"]["code"], "usage")
        self.assertFalse((self.fixture / "request.json").exists())

    def test_out_must_be_empty(self):
        self.out.mkdir()
        (self.out / "answer.md").write_text("earlier")
        done = self.run_drill()
        self.assertEqual(done.returncode, 2)
        self.assertEqual(json.loads(done.stderr)["error"]["code"], "out_not_empty")
        self.assertEqual((self.out / "answer.md").read_text(), "earlier")
        self.assertFalse((self.fixture / "request.json").exists())

    def test_no_retry(self):
        count = self.fixture / "count"
        fake = self.bin / "ap"
        fake.write_text(FAKE_AP.replace("raw = sys.stdin.read()",
                                        "raw = sys.stdin.read()\nopen(os.path.join(fixture, 'count'), 'a').write('x')"))
        fake.chmod(stat.S_IRWXU)
        (self.fixture / "session.jsonl").write_text("")
        self.assertEqual(self.run_drill().returncode, 0)
        self.assertEqual(count.read_text(), "x")
        self.assertEqual(self.record()["invalid"], "no_marker")


if __name__ == "__main__":
    unittest.main()
