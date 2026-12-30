"""The road's program: what each run is given, in which order, and what it never sees (content/skills/lead/scripts/road)."""
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
ROAD = os.path.join(ROOT, "content/skills/lead/scripts/road")
FAKE = """#!/usr/bin/env python3
import sys
a = sys.argv; out = a[a.index("--out") + 1]; name = out.split("/")[-1].split(".")[0]
open(out + ".calls", "a").write("x"); open(out + ".trace", "a").write(a[a.index("--trace-id") + 1] + "\\n")
if name == "judge" and "FAIL" in open(a[a.index("--prompt-file") + 1]).read(): sys.exit(3)
open(out, "w").write(("ANSWER-OF-" + name + " {{not-a-slot}} ") * 30)
"""


class RoadTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.dir = self.tmp.name
        self.runner = os.path.join(self.dir, "runner")
        self.put("runner", FAKE)
        os.chmod(self.runner, 0o755)
        self.put("words.md", "THE-WORDS")
        self.put("people.md", "THE-PEOPLE")
        self.put("sealed.md", "SEALED: a long line of what the Lead expects, which no draft may ever be shown.")

    def put(self, name, text):
        with open(os.path.join(self.dir, name), "w", encoding="utf-8") as f:
            f.write(text)

    def prompt(self, name):
        with open(os.path.join(self.dir, "run", name + ".prompt.md"), encoding="utf-8") as f:
            return f.read()

    def calls(self, name):
        with open(os.path.join(self.dir, "run", name + ".out.md.calls"), encoding="utf-8") as f:
            return f.read()

    def road(self, *args):
        return subprocess.run([sys.executable, "-I", ROAD, args[0], self.dir, *args[1:]], capture_output=True, text=True,
                              env={**os.environ, "ROAD_RUNNER": self.runner})

    def test_each_run_sees_what_its_note_allows_and_no_more(self):
        done = self.road("waves", "--third-arm")
        self.assertEqual(done.returncode, 0, done.stderr)
        a, b = self.prompt("draft-a"), self.prompt("draft-b")
        self.assertIn("THE-WORDS", a)
        self.assertIn("THE-PEOPLE", a)
        self.assertTrue(b.rstrip().endswith(a.rstrip()), "draft B holds the order of draft A to the letter")
        self.assertNotIn(b[: len(b) - len(a)][300:500], a)
        self.assertNotIn("THE-PEOPLE", self.prompt("wishes"))
        for name in os.listdir(os.path.join(self.dir, "run")):
            if name.endswith(".prompt.md"):
                self.assertNotIn("SEALED", self.prompt(name[: -len(".prompt.md")]))
        whole = self.prompt("one-architecture")
        for part in ("draft-a", "draft-b", "judge", "wishes", "prices"):
            self.assertIn("ANSWER-OF-" + part, whole)
        self.assertNotIn("ANSWER-OF-critic", whole)
        self.assertIn("ANSWER-OF-critic", self.prompt("second-pass"))
        self.assertLess(self.prompt("final-1").index("ANSWER-OF-one-architecture"), self.prompt("final-1").index("ANSWER-OF-second-pass"))
        self.assertGreater(self.prompt("final-2").index("ANSWER-OF-one-architecture"), self.prompt("final-2").index("ANSWER-OF-second-pass"))

    def test_an_answer_that_stands_is_not_paid_twice(self):
        self.put("people.md", "FAIL")
        broken = self.road("waves")
        self.assertNotEqual(broken.returncode, 0)
        self.assertIn("judge brought no answer (exit 3)", broken.stderr)
        self.assertFalse(os.path.exists(os.path.join(self.dir, "run", "one-architecture.out.md")))
        self.road("waves")
        self.assertEqual(self.calls("draft-a"), "x")
        self.put("words.md", "OTHER-WORDS")
        self.put("people.md", "THE-PEOPLE")
        self.assertEqual(self.road("prompts").returncode, 0)  # the Lead reads them first: the old answers may not pass for new ones
        self.assertEqual(self.road("waves").returncode, 0)
        self.assertEqual(self.calls("draft-a"), "xx", "an answer to a prompt that changed is not kept")
        self.assertTrue(os.path.exists(os.path.join(self.dir, "run", "draft-a.out.before.md")))

    def test_the_runs_of_one_step_stay_one_series_with_its_limit(self):
        self.assertEqual(self.road("waves").returncode, 0)
        self.put("words.md", "OTHER-WORDS")
        self.assertEqual(self.road("waves").returncode, 0)
        with open(os.path.join(self.dir, "run", "draft-a.out.md.trace"), encoding="utf-8") as f:
            first, second = f.read().split()
        self.assertNotEqual(first, second)
        # as series_of in scripts/ap-adhoc-run cuts it
        self.assertEqual(re.sub(r"-[0-9a-f]{7,40}$", "", first), re.sub(r"-[0-9a-f]{7,40}$", "", second))
        self.assertTrue(re.sub(r"-[0-9a-f]{7,40}$", "", first).endswith("-draft-a"))

    def test_the_prompts_can_be_read_before_anything_runs(self):
        done = self.road("prompts")
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(sorted(os.listdir(os.path.join(self.dir, "run"))), ["draft-a.prompt.md", "draft-b.prompt.md", "wishes.prompt.md"])
        self.put("sealed.md", "")
        self.assertIn("sealed.md is empty", self.road("prompts").stderr)

    def test_a_sealed_line_in_a_draft_ends_the_run(self):
        with open(os.path.join(self.dir, "sealed.md"), encoding="utf-8") as f:
            self.put("people.md", f.read())
        done = self.road("waves")
        self.assertNotEqual(done.returncode, 0)
        self.assertIn("a line of sealed.md stands in the prompt of a draft", done.stderr)
        self.assertEqual(os.listdir(os.path.join(self.dir, "run")), [])

    def test_the_level_below_keeps_the_two_systems_apart(self):
        self.put("architecture.md", "THE-WHOLE")
        self.put("pair.json", json.dumps({"one_system": "ONE-S", "other_system": "OTHER-S", "settled": "SETTLED", "own_rows": "ROWS-1", "other_rows": "ROWS-2"}))
        done = self.road("below")
        self.assertEqual(done.returncode, 0, done.stderr)
        first, second = self.prompt("system-one"), self.prompt("system-two")
        self.assertIn("YOUR SYSTEM: ONE-S", first)
        self.assertIn("YOUR SYSTEM: OTHER-S", second)
        self.assertLess(first.index("ROWS-1"), first.index("ROWS-2"))
        self.assertLess(second.index("ROWS-2"), second.index("ROWS-1"))
        for text in (first, second):
            self.assertIn("ANSWER-OF-seam", text)
            self.assertNotIn("THE-WHOLE", text)
        self.assertIn("ANSWER-OF-reader", self.prompt("ruling"))


if __name__ == "__main__":
    unittest.main()
