"""Tests of the skill interview: content/skills/interview/scripts/interview and assets/answers.js, whose copied text the
script reads. The tests that run answers.js need node.
Run: python3 -I -B -m unittest discover -s ci -p 'test_interview.py'
"""
import copy
import importlib.machinery
import importlib.util
import json
import os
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


SESSION = "0a1b2c3d-0000-4000-8000-000000000000"  # an invented session, whose record names an invented model
PROPOSER = f"claude-invented-9, session {SESSION[:8]}"


def run(*words, session=SESSION, model="claude-invented-9"):
    with tempfile.TemporaryDirectory(prefix="interview-record.") as home:
        record = Path(home) / "projects/a-place" / f"{SESSION}.jsonl"
        record.parent.mkdir(parents=True)
        record.write_text("\n".join(json.dumps(line) for line in (
            {"type": "assistant", "message": {"model": "claude-older-1"}}, {"type": "assistant", "message": {"model": model}},
            {"type": "assistant", "message": {"model": "<synthetic>"}}, {"type": "user", "message": {"model": "claude-quoted-2"}})), encoding="utf-8")
        env = {**{k: v for k, v in os.environ.items() if k != "CLAUDE_CODE_SESSION_ID"}, "CLAUDE_CONFIG_DIR": home, **({"CLAUDE_CODE_SESSION_ID": session} if session else {})}
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *map(str, words)], capture_output=True, text=True, timeout=60, env=env)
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

    # spec: specs/ap/interview.md#R5
    # spec: specs/ap/interview.md#R6
    def test_each_fault_is_refused_by_its_code(self):
        faults = {
            "default_missing@questions/1-1": lambda r: r["questions"][0].pop("default"),
            "default_malformed@questions/1-1": lambda r: r["questions"][0].update(default=2),
            "default_malformed@questions/1-2": lambda r: r["questions"][1].update(default=[2, 0]),
            "shows_malformed@questions/1-2": lambda r: r["questions"][1].update(shows=["one alone"]),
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
            "show_missing@questions/1-2": lambda r: (r.update(stage="design"), r["questions"][1].pop("show")),
            "too_long@criteria/C1: pass and fail together": lambda r: r["criteria"][0].update({"pass": "가" * 200, "fail": "나" * 200}),
            "too_long@questions/1-1: ask": lambda r: r["questions"][0].update(ask="가" * 401),
            "people_malformed@round": lambda r: r.update(people={"The Owner": "the owner"}),
            "asked_unknown@questions/1-1": lambda r: r["questions"][0].update(asked="owner"),
            "again_malformed@questions/1-1": lambda r: r["questions"][0].update(again_of="1-1"),
            "use_malformed@criteria/C1": lambda r: r["criteria"][0].update(use_action="a button"),
            "round_empty@round": lambda r: r.update(questions=[], proposals=[], criteria=[]),
            "now_missing@questions/1-1": lambda r: r["questions"][0].pop("now"),
            "now_malformed@questions/1-1": lambda r: r["questions"][0].update(now=2),
            "now_malformed@questions/1-2": lambda r: r["questions"][1].update(now="a way of old"),
            "against_missing@questions/1-4": lambda r: r["questions"][3].pop("against"),
            **{f"against_missing@questions/{i + 1}"[:-1] + f"1-{i + 1}": lambda r, i=i, value=value: r["questions"][i].update(against=value) for i, value in enumerate((" ", "None", "없음"))},
            "against_missing@questions/1-4: ": lambda r: r["questions"][3].update(against="none found in "),
            "not_shown_on_a_page@questions/1-1: because": lambda r: r["questions"][0].update(because=None),
            "not_shown_on_a_page@questions/1-2: against": lambda r: r["questions"][1].update(against=None),
            "not_shown_on_a_page@questions/1-3: now": lambda r: r["questions"][2].update(now=None),
            "proposer_unknown@questions/1-1": lambda r: r["questions"][0].update(by="somebody"),
            "too_long@1-1: seen has": lambda r: r["questions"][0].update(why="가" * 1400, because="나" * 1400, shows=["다" * 700, "라" * 700]),
            "too_long@all: text has": lambda r: r.update(title="가" * 400),
            "too_long@1-1: asked has": lambda r: r.update(people={"a" * 65: "one", "b": "two"}),
        }
        for code, change in faults.items():
            with self.subTest(code):
                status, _, err = run("check", self.round(change))
                self.assertEqual(status, 1)
                self.assertIn(code, err)


    # spec: specs/ap/interview.md#R37
    def test_the_program_writes_who_proposes_once_and_from_the_record_of_the_session(self):
        path = self.round(lambda r: (r.update(people={"owner": "the owner", "second": "the sister"}), r["questions"][1].update(by="second")))
        before = path.read_text(encoding="utf-8")
        self.assertIn("proposer_unknown@round", run("check", path, session=None)[2])
        self.assertEqual(path.read_text(encoding="utf-8"), before)
        self.assertEqual(run("check", path)[0], 0)
        signed = json.loads(path.read_text(encoding="utf-8"))
        self.assertEqual([item["by"] for kind in MODULE.KINDS for item in signed[kind]], [PROPOSER, "the sister (second)", PROPOSER, PROPOSER, PROPOSER, PROPOSER])
        self.assertEqual(run("page", path, model="claude-another-3")[0], 0)  # a later session changes nothing that he was shown
        self.assertEqual(json.loads(path.read_text(encoding="utf-8")), signed)

    # spec: specs/ap/interview.md#R5
    def test_a_page_needs_the_proof_too_and_an_old_answer_does_not(self):
        old = self.round(lambda r: [r.pop(name) for name in ("stage", "whole", "basis", "counsel", "changed")] + [q.pop(name) for q in r["questions"] for name in ("now", "against")])
        design = self.dir / "design.html"
        design.write_text("<!-- interview -->", encoding="utf-8")
        status, out, err = run("page", old, design)
        self.assertEqual((status, out), (1, ""))
        self.assertIn("stage_unknown@round", err)
        self.assertEqual(run("read", old, self.answer(count=0, digest=MODULE.digest_of(json.loads(old.read_text(encoding="utf-8")))))[0], 0)

    def test_a_plan_round_with_what_he_sees_passes(self):
        path = self.round(lambda r: (r.update(stage="plan"), [q.update(show="he prints from the screen") for q in r["questions"]]))
        self.assertEqual(run("check", path)[0], 0)


class Page(Case):
    def design(self, text):
        path = self.dir / "design.html"
        path.write_text(text, encoding="utf-8")
        return path

    # spec: specs/ap/interview.md#R26
    def test_the_marker_stands_once(self):
        for text in ("<body></body>", "<!-- interview --><!-- interview -->"):
            status, _, err = run("page", self.round(), self.design(text))
            self.assertEqual(status, 1)
            self.assertIn("marker_count@design", err)

    # spec: specs/ap/interview.md#R26
    def test_without_a_design_the_plain_page_is_printed(self):
        status, out, err = run("page", self.round())
        self.assertEqual(status, 0, err)
        self.assertIn("window.Interview = Interview;", out)
        self.assertNotIn("<!-- interview -->", out)
        status, _, err = run("page", self.round(lambda r: r["questions"][2].update(default=["b", "a"])))
        self.assertEqual(status, 1)
        self.assertIn("design_needed@questions/1-3", err)

    # spec: specs/ap/interview.md#R26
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

    # spec: specs/ap/interview.md#R11
    def test_words_behind_the_line_of_open_items_are_his_words_on_the_whole(self):
        status, out, err = run("read", self.round(), self.answer("[꼭 답할 것 중 남음] 1-4", "#look a mood", "  덧붙임: the second picture", count=0))
        self.assertEqual(status, 0, err)
        self.assertIn("**His words on the whole:** #look a mood the second picture", out)
        status, out, err = run("read", self.round(), self.answer("#all", "  덧붙임: one thing", "[화면에서 보지 않음] 1-2", "and another", count=0))
        self.assertIn("**His words on the whole:** one thing and another", out, err)
        self.assertIn("- 1-2 *not seen*", out)

    def test_a_note_that_begins_like_a_line_of_ours_loses_nothing(self):
        out = run("read", self.round(), self.answer("#1-1 a question", "  → (2) other", "  덧붙임: see", "#1-1 again", "→ and there", "덧붙임: too"))[1]
        self.assertIn("His words: see #1-1 again → and there 덧붙임: too", out)

    def test_a_line_that_the_terminal_broke_is_joined(self):
        status, out, _ = run("read", self.round(), self.answer("#1-1 a question", "with options?", "  → (2)", "other", "  덧붙임: first", "second"))
        self.assertEqual(status, 0)
        self.assertIn("- 1-1 **his** a question with options? → other. His words: first second", out)

    def test_the_end_marker_in_his_own_words_cuts_nothing(self):
        status, out, _ = run("read", self.round(), self.answer("#1-1 a question", "  → (2) other", "  덧붙임: I wrote [답 끝] here", "[화면에서 보지 않음] 1-2"))
        self.assertEqual(status, 0)
        self.assertIn("1 of them he never had on the screen", out)

    # spec: specs/ap/interview.md#R8
    # spec: specs/ap/interview.md#R10
    def test_what_cannot_be_trusted_is_refused(self):
        cases = {
            "answer_of_another_round": self.answer(count=0, round_number=2).read_text(),
            "answer_to_another_wording": self.answer(count=0, digest="0" * 8).read_text(),
            "answer_without_head": "1-1 other",
            "unknown_item@9-9": self.answer("#9-9 x").read_text(),
            "unknown_item@look": self.answer("#1-1 x", "  → (2) other", "  덧붙임: his note", "#look a mood", "  덧붙임: of something else").read_text(),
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
        script = MODULE.page(self.form, MODULE.MARKER).removeprefix("<script>").removesuffix("</script>")
        path = self.dir / "page.cjs"
        path.write_text(BROWSER + script + body, encoding="utf-8")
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
                     '→ {"order": ["b", "a"]}', "not ask for → out", "→ feels wrong to him. His words: two ⏎ lines #1-1"):
            self.assertIn(line, out)

    def test_what_he_did_not_see_or_answer_comes_back_by_name(self):
        text = self.node("Interview.saw('1-1'); Interview.saw('C1'); Interview.note('1-4', 'later'); console.log(Interview.text());")
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        status, out, err = run("read", self.round(), self.dir / "a.txt")
        self.assertEqual(status, 0, err)
        self.assertIn("3 of them he never had on the screen", out)
        self.assertIn("Open: 1-4.", out)
        self.assertIn("His words: later", out)

    # spec: specs/ap/interview.md#R7
    # spec: specs/ap/interview.md#R9
    def test_the_press_itself_is_kept_and_missing_names_what_is_not_drawn(self):
        out = self.node("""Interview.set('1-1', 1); Interview.set('1-1', 0); Interview.set('1-2', [0]); Interview.set('1-2', null);
console.log(JSON.stringify([Interview.changes(), Interview.pressed('1-1'), Interview.pressed('1-2'), Interview.get('1-2'), Interview.missing()]));""")
        self.assertEqual(json.loads(out), [["1-1"], True, False, [0, 2], ["1-2", "1-3", "1-4", "P1", "C1"]])

    # spec: specs/ap/interview.md#R11
    def test_his_line_breaks_come_back_as_he_made_them(self):
        text = self.node("Interview.note('1-1', 'one line\\nand  another\\n\\nthe last '); Interview.note('all', 'a\\nb'); console.log(Interview.text());")
        paste = MODULE.Paste(self.form, text)
        self.assertEqual((paste.of("1-1")["note"], paste.changed["all"]["note"]), ("one line\nand another\n\nthe last", "a\nb"))
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        self.assertIn("His words: one line ⏎ and another ⏎  ⏎ the last", run("read", self.round(), self.dir / "a.txt")[1])

    # spec: specs/ap/interview.md#R7
    def test_a_question_to_answer_first_hides_what_we_recommend_and_why(self):
        names = "console.log(JSON.stringify(Interview.parts('1-4').map(p => p.name)));"
        before, after = json.loads(self.node(names)), json.loads(self.node("Interview.set('1-4', 1);" + names))
        self.assertEqual((set(after) - set(before), {"shows", "options"} <= set(before)), ({"default", "because", "against"}, True))

    # spec: specs/ap/interview.md#R37
    def test_the_way_until_now_and_what_speaks_against_come_to_the_page_and_into_what_is_kept(self):
        self.form["questions"][0].update(now=1, by="x")
        self.form["questions"][1].update(now=[0, 1])
        self.form["questions"][3].update(now="none")
        out = json.loads(self.node("console.log(JSON.stringify(['1-1', '1-2', '1-3', '1-4'].map(id => Object.fromEntries(Interview.parts(id).map(p => [p.name, p.text])))));"))
        self.assertEqual([item["now"] for item in out], ["other", "a / b", "8", "따로 정해 둔 것이 없었습니다"])
        self.assertEqual((out[0]["against"], out[0]["by"]), ("what speaks against it", "x"))
        made = MODULE.rows_of(self.form, MODULE.Untouched(self.form), {}, "", None, None, [])
        for index, key in enumerate(("1-1", "1-2", "1-3")):
            self.assertIn(f"지금까지는: {out[index]['now']}", made[f"{self.form['id']}-r1-{key}"]["row"]["seen"])
        self.assertIn("추천에 반대되는 점: what speaks against it", made[f"{self.form['id']}-r1-1-4"]["row"]["seen"])

    # spec: specs/ap/interview.md#R37
    def test_he_reads_in_words_that_nobody_found_anything_against_it_and_where(self):
        said, design = "이 안에 반대되는 점을 아무도 찾지 못했습니다 (찾아본 곳: palantir/docs)", self.dir / "design.html"
        design.write_text("<!-- interview -->", encoding="utf-8")
        path = self.round(lambda r: [q.update(against="none found in palantir/docs") for q in r["questions"]])
        self.assertEqual(run("check", path)[::2], (0, ""))
        self.assertEqual({q["against"] for q in json.loads(path.read_text(encoding="utf-8"))["questions"]}, {"none found in palantir/docs"})
        self.assertEqual(run("page", path, design)[0], 0)
        self.form = round_ = MODULE.load(path)
        shown = json.loads(self.node("console.log(JSON.stringify(Interview.parts('1-1').filter(p => p.name === 'against').map(p => [p.text, p.value])));"))
        self.assertEqual(shown, [[said, said]])
        self.assertNotIn("against", json.loads(self.node("console.log(JSON.stringify(Interview.parts('1-4').map(p => p.name)));")))
        made = MODULE.rows_of(round_, MODULE.Untouched(round_), {}, "", None, None, [])
        self.assertIn(f"추천에 반대되는 점: {said}", made[f"{round_['id']}-r1-1-1"]["row"]["seen"])
        for value in ("nothing but its price", "none.", "없음 (값만 빼고)"):  # his reader judges these, no program
            self.assertEqual(MODULE.load(self.round(lambda r: r["questions"][0].update(against=value)))["questions"][0]["against"], value)

    # spec: specs/ap/interview.md#R40
    def test_the_message_holds_every_text_that_a_row_will_say_he_saw_and_nothing_else(self):
        def change(r):
            r.update(title="The <tea> room", whole="two *rooms*")
            r["questions"].pop()
            r["questions"][0].update(because=None, against=None, now="none")
            r["questions"][1].update(against="none found in two books", now=[0, 1])
        path = self.round(change)
        status, out, err = run("message", path)
        self.assertEqual(status, 0, err)
        written = self.dir / "r1.message.md"
        self.assertEqual(written.read_text(encoding="utf-8"), out)
        round_ = MODULE.load(path)
        self.assertEqual({item["by"] for kind in MODULE.KINDS for item in round_[kind]}, {PROPOSER})
        self.assertEqual(MODULE.not_in(round_, out), [])
        first = out.split("**1-1. ")[1].split("**1-2. ")[0]
        self.assertFalse([label for label in ("추천하는 까닭", "반대되는 점", "null", "None", "보여 드리지") if label in first], first)
        self.assertIn("- a. one (추천): what follows from one\n- b. other: what follows from other\n", first)
        self.assertIn("- a. a (추천) (지금까지): what follows from a\n", out)
        self.assertIn("찾지 못했습니다 (찾아본 곳: two books)", out)
        self.assertIn(f"제안한 이: {PROPOSER}", out)
        # Each of these is refused, and no message is written for it.
        for code, change_ in (("first_needs_a_page@questions/1-4", lambda r: None), ("against_missing@questions/1-1", lambda r: (r["questions"].pop(), r["questions"][0].update(against=""))),
                              ("design_needed@questions/1-3", lambda r: (r["questions"].pop(), r["questions"][2].update(default=["b", "a"]))), ("counsel_missing@claude", lambda r: (r["questions"].pop(), r["counsel"].pop("claude")))):
            written.unlink(missing_ok=True)
            status, out, err = run("message", self.round(change_))
            self.assertEqual((status, out, written.exists()), (1, "", False))
            self.assertIn(code, err)

    # spec: specs/ap/interview.md#R40
    def test_the_message_names_the_one_who_proposed_and_not_the_one_who_runs_it(self):
        def change(r):
            r["questions"].pop()
            r.update(people={"owner": "the owner"})
        for by, said in ((SESSION[:8], PROPOSER), ("owner", "the owner (owner)")):
            path = self.round(change)
            self.assertEqual(run("message", path, "--by", by)[0], 0)
            self.assertEqual({item["by"] for kind in MODULE.KINDS for item in MODULE.load(path)[kind]}, {said})
        status, _, err = run("message", self.round(change), "--by", "somebody")
        self.assertEqual(status, 1)
        self.assertIn("proposer_unknown@", err)
        # One item of a person, named in the file, stays his; what a program wrote for another session is not silently kept.
        path = self.round(lambda r: (change(r), r["questions"][0].update(by="owner")))
        self.assertEqual(run("message", path)[0], 0)
        self.assertEqual([item["by"] for item in MODULE.load(path)["questions"]], ["the owner (owner)", PROPOSER, PROPOSER])
        status, _, err = run("message", path, "--by", "owner")
        self.assertEqual(status, 1)
        self.assertIn(f"proposer_known@questions/1-2: the round file says {PROPOSER}", err)

    # spec: specs/ap/interview.md#R9
    def test_words_beside_a_default_that_he_did_not_press_are_not_his_tick(self):
        text = self.node("Interview.note('1-1', 'do not do that'); Interview.note('1-4', 'later'); Interview.set('1-2', [0, 2]); console.log(Interview.text());")
        self.assertIn("  → 안 누름, 추천은 (1) one\n  덧붙임: do not do that", text)
        paste = MODULE.Paste(self.form, text)
        self.assertEqual([(key, paste.of(key)["pressed"]) for key in paste.items], [("1-1", "no"), ("1-2", "yes"), ("1-3", "not_seen"), ("1-4", "no"), ("P1", "not_seen"), ("C1", "not_seen")])
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        self.assertIn("- 1-1 *our default, he only wrote* a question with options? → one. His words: do not do that", run("read", self.round(), self.dir / "a.txt")[1])
        before = text.replace("누르거나", "고르거나").replace("안 누름, 추천은 ", "")  # the page before the press was kept
        paste = MODULE.Paste(self.form, before)
        self.assertEqual([paste.of(key)["pressed"] for key in ("1-1", "1-2", "1-3", "1-4")], ["not_known", "not_known", "not_seen", "no"])

    # spec: specs/ap/interview.md#R35
    def test_none_of_the_options_in_his_own_words_comes_back_as_such(self):
        text = self.node("""Interview.none('1-1', true); Interview.note('1-1', 'only on Sundays'); Interview.none('1-2', true); Interview.set('1-4', 0); Interview.none('1-4', true); Interview.note('1-4', 'my aunt');
Interview.none('P1', true); Interview.set('P1', false); Interview.none('C1', true); Interview.set('C1', null);
console.log(JSON.stringify([Interview.text(), Interview.open(), Interview.none('1-1'), Interview.pressed('1-1'), Interview.get('1-1'), Interview.none('P1'), Interview.changed('C1'), Interview.parts('1-4').map(p => p.name)]));""")
        text, left, none, pressed, value, out_, changed, parts = json.loads(text)
        self.assertEqual((left, none, pressed, value, out_, changed), (["1-2"], True, True, None, False, False))
        self.assertNotIn("default", parts)
        self.assertIn("#1-1 a question with options?\n  → 이 중에 없음, 제 말이 답입니다\n  덧붙임: only on Sundays", text)
        paste = MODULE.Paste(self.form, text)
        self.assertEqual([(paste.of(key)["value"], paste.of(key)["pressed"], paste.of(key)["none"]) for key in ("1-1", "1-2", "1-4")], [(None, "yes", True)] * 3)
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        status, out, err = run("read", self.round(), self.dir / "a.txt")
        self.assertEqual(status, 0, err)
        self.assertIn("- 1-1 **his** a question with options? → none of these. His words: only on Sundays", out)
        self.assertIn("Open: 1-2.", out)

    # spec: specs/ap/interview.md#R35
    def test_an_answer_of_his_own_survives_a_reload_and_ends_with_the_wording(self):
        out = self.node("""Interview.none('1-1', true); const kept = JSON.parse(store['interview:the-key-of-the-intent:1']);
Interview.round.questions[0].options[1] = 'new'; console.log(JSON.stringify([kept.answers['1-1'].none, Interview.none('1-1'), Interview.get('1-1')]));""")
        self.assertEqual(json.loads(out), [True, False, 0])

    # spec: specs/ap/interview.md#R7
    # spec: specs/ap/interview.md#R8
    def test_every_field_with_a_label_comes_to_the_page_and_is_part_of_the_wording(self):
        for question in self.form["questions"]:
            question["by"] = PROPOSER
        out = json.loads(self.node("""console.log(JSON.stringify([Interview.parts('1-1').map(p => [p.name, p.text]), Interview.parts('1-4').map(p => p.name),
Interview.parts('C1').map(p => p.text), Interview.title('P1')]));"""))
        named = [row["name"] for row in MODULE.FIELDS if row["label"] and "question" in row["on"]]
        leaning = [row["name"] for row in MODULE.FIELDS if row.get("leans")]
        self.assertEqual(leaning, ["default", "because", "against"])
        self.assertEqual([name for name, _ in out[0]], named)
        self.assertEqual(dict(out[0])["default"], "one")
        self.assertEqual(out[1:], [[name for name in named if name not in leaning], ["a case that passes", "a case that fails"], "a function he did not ask for"])
        for name in named:
            value = {"options": "['one', 'new']", "default": "1", "now": "0"}.get(name, "'another'")
            out = self.node(f"Interview.set('1-1', 1); Interview.round.questions[0].{name} = {value}; console.log(Interview.pressed('1-1'));")
            self.assertEqual(out.strip(), "false", name)

    # spec: specs/ap/interview.md#R19
    def test_the_page_asks_who_answers_when_the_round_has_two_people(self):
        self.form.update(people={"owner": "the owner", "second": "the sister"})
        self.form["questions"][1]["asked"] = "owner"
        text = self.node("""Interview.set('1-1', 1); Interview.who('owner'); const first = Interview.text(); Interview.who('second');
console.log(JSON.stringify([first, Interview.text(), Interview.asks('1-2'), Interview.people()]));""")
        owner, second, asks, people = json.loads(text)
        self.assertIn("전체 6개 중 누르거나 덧붙인 것 1개. 나머지는 추천대로 두었습니다.\n[답한 사람] owner\n#1-1", owner)
        self.assertIn("전체 5개 중 누르거나 덧붙인 것 0개. 나머지는 추천대로 두었습니다.\n[답한 사람] second\n[꼭", second)
        self.assertEqual((asks, list(people)), (False, ["owner", "second"]))
        self.assertEqual(MODULE.Paste(self.form, second).who, "second")

    # spec: specs/ap/interview.md#R8
    def test_an_answer_to_an_older_wording_is_dropped(self):
        out = self.node("Interview.set('1-1', 1); Interview.round.questions[0].options[1] = 'new'; console.log(Interview.get('1-1'));")
        self.assertEqual(out.strip(), "0")
        out = self.node("Interview.set('1-1', 1); Interview.round.questions[0].show = 'another scene'; console.log(Interview.get('1-1'));")
        self.assertEqual(out.strip(), "0")


if __name__ == "__main__":
    unittest.main()
