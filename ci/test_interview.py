"""Tests of the skill interview: content/skills/interview/scripts/interview and assets/answers.js, whose copied text the
script reads. The tests that run answers.js need node.
Run: python3 -I -B -m unittest discover -s ci -p 'test_interview.py'
"""
import copy
import importlib.machinery
import importlib.util
import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SKILL = Path(__file__).resolve().parent.parent / "content/skills/interview"
SCRIPT = SKILL / "scripts/interview"
LOADER = importlib.machinery.SourceFileLoader("interview_script", str(SCRIPT))
MODULE = importlib.util.module_from_spec(importlib.util.spec_from_loader("interview_script", LOADER))
LOADER.exec_module(MODULE)
# A browser as far as answers.js uses one: storage, an empty document, and a clipboard that refuses.
BROWSER = """
const store = {}; globalThis.localStorage = {getItem: k => k in store ? store[k] : null, setItem: (k, v) => { store[k] = v; }};
globalThis.document = {querySelectorAll: () => [{dataset: {ask: '1-1'}}]}; globalThis.window = globalThis;
"""


def run(*words):
    done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *map(str, words)], capture_output=True, text=True, timeout=60)
    return done.returncode, done.stdout, done.stderr


class Case(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(prefix="interview-test."))
        self.addCleanup(shutil.rmtree, self.dir, True)
        self.form = json.loads(run("form")[1])

    def round(self, change=None):
        round_ = copy.deepcopy(self.form)
        if change:
            change(round_)
        (self.dir / "r1.claude.md").write_text("an answer", encoding="utf-8")
        path = self.dir / "r1.json"
        path.write_text(json.dumps(round_, ensure_ascii=False), encoding="utf-8")
        return path

    def answer(self, *lines, count=1, round_number=1, digest=None):
        path = self.dir / "answer.txt"
        head = f"[인터뷰 답] the-key-of-the-intent 라운드 {round_number} 판 {digest or MODULE.digest_of(self.form)}"
        path.write_text("\n".join([head, f"전체 6개 중 고르거나 덧붙인 것 {count}개. 나머지는 추천대로 두었습니다.", *lines, "[답 끝]"]), encoding="utf-8")
        return path


class Check(Case):
    def test_the_printed_form_is_a_valid_round(self):
        self.assertEqual(run("check", self.round())[:2], (0, "ok: 4 questions, 1 proposals, 1 criteria\n"))

    def test_each_fault_is_refused_by_its_code(self):
        faults = {
            "default_missing@questions/1-1": lambda r: r["questions"][0].pop("default"),
            "default_malformed@questions/1-1": lambda r: r["questions"][0].update(default=2),
            "default_malformed@questions/1-2": lambda r: r["questions"][1].update(default=[2, 0]),
            "options_malformed@questions/1-1": lambda r: r["questions"][0].update(options=["one", "one "]),
            "field_missing@questions/1-3: why": lambda r: r["questions"][2].update(why=" "),
            "field_missing@criteria/C1: fail": lambda r: r["criteria"][0].pop("fail"),
            "same_case_twice@criteria/C1": lambda r: r["criteria"][0].update(fail="a case that passes"),
            "id_twice@proposals/1-1": lambda r: r["proposals"][0].update(id="1-1"),
            "id_malformed@questions/all": lambda r: r["questions"][0].update(id="all"),
            "first_too_many@questions": lambda r: r.update(questions=[{**r["questions"][3], "id": f"q{n}"} for n in range(6)]),
            "stage_unknown@round": lambda r: r.update(stage="build"),
            "field_missing@round: whole": lambda r: r.pop("whole"),
            "field_missing@round: basis": lambda r: r.update(basis=[" "]),
            "counsel_missing@claude": lambda r: r["counsel"].update(claude="absent.md"),
            "counsel_missing@agy": lambda r: r["counsel"].update(agy="none: "),
            "counsel_missing@round": lambda r: r["counsel"].update(claude="none: no quota"),
            "show_missing@questions/1-2": lambda r: r.update(stage="design"),
            "round_empty@round": lambda r: r.update(questions=[], proposals=[], criteria=[]),
        }
        for code, change in faults.items():
            with self.subTest(code):
                status, _, err = run("check", self.round(change))
                self.assertEqual(status, 1)
                self.assertIn(code, err)


    def test_a_page_needs_the_proof_too_and_an_old_answer_does_not(self):
        old = self.round(lambda r: [r.pop(name) for name in ("stage", "whole", "basis", "counsel", "changed")])
        design = self.dir / "design.html"
        design.write_text("<!-- interview -->", encoding="utf-8")
        status, out, err = run("page", old, design)
        self.assertEqual((status, out), (1, ""))
        self.assertIn("stage_unknown@round", err)
        self.assertEqual(run("read", old, self.answer(count=0))[0], 0)

    def test_a_plan_round_with_what_he_sees_passes(self):
        path = self.round(lambda r: (r.update(stage="plan"), [q.update(show="he prints from the screen") for q in r["questions"]]))
        self.assertEqual(run("check", path)[0], 0)


class Page(Case):
    def design(self, text):
        path = self.dir / "design.html"
        path.write_text(text, encoding="utf-8")
        return path

    def test_the_marker_stands_once(self):
        for text in ("<body></body>", "<!-- interview --><!-- interview -->"):
            status, _, err = run("page", self.round(), self.design(text))
            self.assertEqual(status, 1)
            self.assertIn("marker_count@design", err)

    def test_a_question_cannot_end_the_script_element(self):
        round_ = self.round(lambda r: r["questions"][0].update(ask="</script><b>?"))
        status, out, _ = run("page", round_, self.design("<body><!-- interview --></body>"))
        self.assertEqual(status, 0)
        self.assertEqual(out.count("</script>"), 1)
        self.assertNotIn("<b>?", out)


class Read(Case):
    def test_untouched_is_an_assumption_and_the_first_ones_stay_open(self):
        status, out, _ = run("read", self.round(), self.answer("[꼭 답할 것 중 남음] 1-4", "[화면에서 보지 않음] 1-2", "P1", count=0))
        self.assertIn("2 of them he never had on the screen", out)
        self.assertIn("Open: 1-4.", out)
        self.assertIn("- 1-4 a question that decides the design: he answers before he sees the default? → OPEN", out)
        self.assertIn("- P1 *not seen* a function", out)
        self.assertEqual(status, 0)
        self.assertIn("- 1-1 a question with options? → one", out)
        self.assertIn("- 1-2 *not seen* a question where several may hold? → a / c", out)
        self.assertIn("→ 10", out)
        self.assertNotIn("- 1-1 **his**", out)

    def test_a_line_that_the_terminal_broke_is_joined(self):
        status, out, _ = run("read", self.round(), self.answer("#1-1 a question", "with options?", "  → (2)", "other", "  덧붙임: first", "second"))
        self.assertEqual(status, 0)
        self.assertIn("- 1-1 **his** a question with options? → other. His words: first second", out)

    def test_the_end_marker_in_his_own_words_cuts_nothing(self):
        status, out, _ = run("read", self.round(), self.answer("#1-1 a question", "  → (2) other", "  덧붙임: I wrote [답 끝] here", "[화면에서 보지 않음] 1-2"))
        self.assertEqual(status, 0)
        self.assertIn("1 of them he never had on the screen", out)

    def test_what_cannot_be_trusted_is_refused(self):
        cases = {
            "answer_of_another_round": self.answer(count=0, round_number=2).read_text(),
            "answer_to_another_wording": self.answer(count=0, digest="0" * 8).read_text(),
            "answer_without_head": "1-1 other",
            "unknown_item@9-9": self.answer("#9-9 x").read_text(),
            "answer_cut": self.answer("#1-1 x", "  → (2) other", count=2).read_text(),
            "answer_cut@answer: the last line": self.answer("#1-1 x", "  → (2) other", "  덧붙임: half a").read_text().replace("[답 끝]", ""),
            "answer_unreadable@1-1": self.answer("#1-1 x", "  → (3) none").read_text(),
            "answer_unreadable@1-1: the line with → is missing": self.answer("#1-1 x", "  덧붙임: a note").read_text(),
        }
        for code, text in cases.items():
            with self.subTest(code):
                (self.dir / "a.txt").write_text(text, encoding="utf-8")
                status, out, err = run("read", self.round(), self.dir / "a.txt")
                self.assertEqual((status, out), (1, ""))
                self.assertIn(code, err)


@unittest.skipUnless(shutil.which("node"), "node is not installed here; the CI runner has it")
class Script(Case):
    def node(self, body):
        before, after = (SKILL / "assets/answers.js").read_text(encoding="utf-8").split("/*ROUND*/")
        path = self.dir / "page.cjs"
        path.write_text(BROWSER + before + json.dumps({**self.form, "digest": MODULE.digest_of(self.form)}) + after + body, encoding="utf-8")
        done = subprocess.run(["node", str(path)], capture_output=True, text=True, timeout=60)
        self.assertEqual(done.returncode, 0, done.stderr)
        return done.stdout

    def test_what_the_page_copies_is_what_the_script_reads(self):
        text = self.node("""
Interview.set('1-1', 1); Interview.set('1-2', [2, 1]); Interview.set('1-3', {order: ['b', 'a']}); Interview.set('1-4', 1); Interview.set('P1', false);
Interview.set('C1', true); Interview.note('C1', 'two\\nlines #1-1'); Interview.note('all', 'the whole');
console.log(Interview.text());""")
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        status, out, err = run("read", self.round(), self.dir / "a.txt")
        self.assertEqual(status, 0, err)
        for line in ("6 items. 6 he chose", "Open: none.", "sees the default? → that", "**His words on the whole:** the whole", "options? → other", "hold? → b / c",
                     '→ {"order": ["b", "a"]}', "not ask for → out", "→ feels wrong to him. His words: two lines #1-1"):
            self.assertIn(line, out)

    def test_what_he_did_not_see_or_answer_comes_back_by_name(self):
        text = self.node("Interview.saw('1-1'); Interview.saw('C1'); Interview.note('1-4', 'later'); console.log(Interview.text());")
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        status, out, err = run("read", self.round(), self.dir / "a.txt")
        self.assertEqual(status, 0, err)
        self.assertIn("3 of them he never had on the screen", out)
        self.assertIn("Open: 1-4.", out)
        self.assertIn("His words: later", out)

    def test_back_to_the_default_is_no_change_and_missing_names_what_is_not_drawn(self):
        out = self.node("Interview.set('1-1', 1); Interview.set('1-1', 0); console.log(JSON.stringify([Interview.changes(), Interview.missing()]));")
        self.assertEqual(json.loads(out), [[], ["1-2", "1-3", "1-4", "P1", "C1"]])

    def test_an_answer_to_an_older_wording_is_dropped(self):
        out = self.node("Interview.set('1-1', 1); Interview.round.questions[0].options[1] = 'new'; console.log(Interview.get('1-1'));")
        self.assertEqual(out.strip(), "0")
        out = self.node("Interview.set('1-1', 1); Interview.round.questions[0].show = 'another scene'; console.log(Interview.get('1-1'));")
        self.assertEqual(out.strip(), "0")


if __name__ == "__main__":
    unittest.main()
