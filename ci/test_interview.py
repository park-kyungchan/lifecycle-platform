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

    def test_check_enforces_intent_key_and_utf8_byte_caps_across_all_stages(self):
        # 601 bytes: 200 * 3-byte Korean chars (600) + 'a' (1)
        korean_601 = "가" * 200 + "a"
        # Synthesized check: "Pass: " (6) + "가"*130 (390) + " | Fail: " (9) + "나"*132 (396) = 801 bytes
        long_pass = "가" * 130
        long_fail = "나" * 132
        self.assertEqual(len(korean_601.encode("utf-8")), 601)
        self.assertEqual(len(f"Pass: {long_pass} | Fail: {long_fail}".encode("utf-8")), 801)

        def base_design(r):
            r["stage"] = "design"
            for q in r["questions"]:
                q["show"] = "he sees the change"

        cases = {
            "bytes_too_long@criteria/C1: text exceeds 600 UTF-8 bytes": lambda r: (
                base_design(r),
                r["criteria"][0].update(text=korean_601),
            ),
            "bytes_too_long@criteria/C1: check exceeds 800 UTF-8 bytes": lambda r: (
                base_design(r),
                r["criteria"][0].update(**{"pass": long_pass, "fail": long_fail}),
            ),
            "bytes_too_long@criteria/C1: baseline exceeds 300 UTF-8 bytes": lambda r: (
                base_design(r),
                r["criteria"][0].update(baseline="다" * 100 + "a"),
            ),
            "id_not_intent_key@round": lambda r: (
                base_design(r),
                r.update(id="Bad_Key"),
            ),
            "questions_too_many@round": lambda r: (
                base_design(r),
                r.update(questions=[{**r["questions"][0], "id": f"q{i}", "show": "shown"} for i in range(26)]),
            ),
            "criteria_too_many@round": lambda r: (
                base_design(r),
                r.update(criteria=[{**r["criteria"][0], "id": f"C{i}"} for i in range(51)]),
            ),
            "focus_unknown@questions/1-1": lambda r: (
                base_design(r),
                r["questions"][0].update(focus="not_a_focus"),
            ),
            "entry_mode_unknown@round": lambda r: (
                base_design(r),
                r.update(entry_mode="freestyle"),
            ),
            "bytes_too_long@questions/1-1: ask exceeds 600 UTF-8 bytes": lambda r: (
                base_design(r),
                r["questions"][0].update(ask="가" * 200),
            ),
        }
        for code, change in cases.items():
            with self.subTest(code):
                status, _, err = run("check", self.round(change))
                self.assertEqual(status, 1)
                self.assertIn(code, err)

        # Cumulative >12 criteria (up to 50) and optional outcome/first_user pass in design stage
        many_ok = self.round(lambda r: (
            base_design(r),
            r.update(criteria=[{**r["criteria"][0], "id": f"C{i}"} for i in range(15)]),
        ))
        self.assertEqual(run("check", many_ok)[0], 0)


class ReadApIntent(Case):
    def round_with(self, change=None):
        round_ = copy.deepcopy(self.form)
        if change:
            change(round_)
        (self.dir / "r1.claude.md").write_text("an answer", encoding="utf-8")
        path = self.dir / "r1.json"
        path.write_text(json.dumps(round_, ensure_ascii=False), encoding="utf-8")
        return path, round_

    def answer_for(self, round_, *lines, count=0):
        path = self.dir / "answer.txt"
        head = f"[인터뷰 답] {round_['id']} 라운드 {round_['round']} 판 {MODULE.digest_of(round_)}"
        path.write_text("\n".join([head, f"전체 {len(round_['questions'])+len(round_['proposals'])+len(round_['criteria'])}개 중 고르거나 덧붙인 것 {count}개. 나머지는 추천대로 두었습니다.", *lines, "[답 끝]"]), encoding="utf-8")
        return path

    def test_read_ap_intent_envelope_and_cli_flags(self):
        rpath, round_ = self.round_with(lambda r: (
            r["questions"][0].update(focus="ontology_fit"),
            r["criteria"][0].update(baseline="0/10 today"),
        ))
        apath = self.answer_for(
            round_,
            "#1-1 a question with options?",
            "  → (2) other",
            "#1-4 a question that decides the design?",
            "  → (1) this",
            "  덧붙임: choose this",
            count=2,
        )
        status, out, err = run(
            "read", "--format", "ap-intent",
            "--request-id", "req-sync-1",
            "--agent", "build-a",
            "--session", "sess-1",
            "--origin", "req-orig-1",
            "--by", "req-by-1",
            "--outcome", "one line outcome",
            "--first-user", "operator",
            "--directory", "/root/workspace/work/demo",
            "--entry-mode", "design_first",
            rpath, apath,
        )
        self.assertEqual(status, 0, err)
        data = json.loads(out)
        self.assertEqual(set(data.keys()), {"sync", "diagnostics"})
        sync = data["sync"]
        self.assertEqual(sync["op"], "sync")
        self.assertEqual(sync["intent"], "the-key-of-the-intent")
        self.assertEqual(sync["round"], 1)
        self.assertEqual(sync["request_id"], "req-sync-1")
        self.assertEqual(sync["agent"], "build-a")
        self.assertEqual(sync["session"], "sess-1")
        self.assertEqual(sync["origin"], "req-orig-1")
        self.assertEqual(sync["by"], "req-by-1")
        self.assertEqual(sync["outcome"], "one line outcome")
        self.assertEqual(sync["first_user"], "operator")
        self.assertEqual(sync["directory"], "/root/workspace/work/demo")
        self.assertEqual(sync["entry_mode"], "design_first")
        self.assertEqual(sync["questions"][0]["focus"], "ontology_fit")
        self.assertTrue(sync["questions"][0]["question"].startswith("[r1/1-1] "))
        self.assertEqual(sync["questions"][0]["answer"], "")
        self.assertEqual(sync["questions"][1]["answer"], "[default_taken]")
        self.assertEqual(sync["questions"][2]["answer"], "[default_taken]")
        self.assertEqual(sync["questions"][3]["answer"], "")
        self.assertEqual(sync["answers"], [
            {"question": 1, "answer": "[owner:req-by-1] other"},
            {"question": 4, "answer": "[owner:req-by-1] this — note: choose this"},
        ])
        self.assertEqual(sync["criteria"], [{
            "statement": "one claim that can be checked",
            "check": "Pass: a case that passes | Fail: a case that fails",
            "baseline": "0/10 today",
        }])
        self.assertTrue(data["diagnostics"]["ready_to_assume"])

        # Without --by, sync omits answers/by and records owner_picks_pending_by
        status2, out2, err2 = run("read", "--format", "ap-intent", rpath, apath)
        self.assertEqual(status2, 0, err2)
        d2 = json.loads(out2)
        self.assertNotIn("by", d2["sync"])
        self.assertNotIn("answers", d2["sync"])
        self.assertEqual(len(d2["diagnostics"]["owner_picks_pending_by"]), 2)
        self.assertEqual(d2["sync"]["questions"][0]["answer"], "[owner] other")

        # Unknown flag / invalid format exit 2
        self.assertEqual(run("read", "--format", "bogus", rpath, apath)[0], 2)
        self.assertEqual(run("read", "--unknown-flag", "x", rpath, apath)[0], 2)

    def test_read_ap_intent_unseen_blocks_ready_to_assume_and_excludes_unseen_criteria(self):
        rpath, round_ = self.round_with(lambda r: r["criteria"].append(
            {"id": "C2", "group": "g", "text": "seen criterion", "pass": "ok", "fail": "bad"}
        ))
        apath = self.answer_for(
            round_,
            "#1-4 a question that decides the design?",
            "  → (1) this",
            "[화면에서 보지 않음] C1 1-2",
            count=1,
        )
        status, out, err = run("read", "--format", "ap-intent", "--by", "req-by-1", rpath, apath)
        self.assertEqual(status, 0, err)
        data = json.loads(out)
        self.assertFalse(data["diagnostics"]["ready_to_assume"])
        self.assertEqual(data["diagnostics"]["unseen_criteria"], ["C1"])
        self.assertEqual(data["diagnostics"]["unseen_questions"], ["1-2"])
        self.assertEqual([c["statement"] for c in data["sync"]["criteria"]], ["seen criterion"])
        self.assertEqual(data["sync"]["questions"][1]["answer"], "")

    def test_read_ap_intent_preserves_accepted_and_rejected_proposals(self):
        rpath, round_ = self.round_with(lambda r: r["proposals"].extend([
            {"id": "P2", "name": "keep me", "text": "accepted by default"},
            {"id": "P3", "name": "unseen prop", "text": "never displayed"},
        ]))
        apath = self.answer_for(
            round_,
            "#P1 a function he did not ask for",
            "  → 빼기",
            "  덧붙임: not needed",
            "#P2 keep me",
            "  → 넣기",
            "  덧붙임: keep with tweak",
            "[화면에서 보지 않음] P3",
            count=2,
        )
        status, out, err = run("read", "--format", "ap-intent", rpath, apath)
        self.assertEqual(status, 0, err)
        diag = json.loads(out)["diagnostics"]
        self.assertEqual([p["id"] for p in diag["rejected_proposals"]], ["P1"])
        self.assertEqual(diag["rejected_proposals"][0]["note"], "not needed")
        self.assertEqual([p["id"] for p in diag["accepted_proposals"]], ["P2"])
        self.assertEqual(diag["accepted_proposals"][0]["note"], "keep with tweak")
        self.assertEqual(diag["unseen_proposals"], ["P3"])
        self.assertEqual({(n["kind"], n["id"]) for n in diag["notes_orders"]}, {("proposals", "P1"), ("proposals", "P2")})

    def test_read_ap_intent_default_plus_note_never_quotes_default_as_owner_words(self):
        rpath, round_ = self.round_with()
        apath = self.answer_for(
            round_,
            "#1-1 a question with options?",
            "  → (1) one",
            "  덧붙임: keep default but verify timing",
            count=1,
        )
        status, out, err = run("read", "--format", "ap-intent", "--by", "req-by-1", rpath, apath)
        self.assertEqual(status, 0, err)
        data = json.loads(out)
        self.assertEqual(data["sync"]["questions"][0]["answer"], "[default_taken]")
        self.assertNotIn("answers", data["sync"])
        self.assertNotIn("by", data["sync"])
        self.assertEqual(data["diagnostics"]["owner_picks_pending_by"], [])
        self.assertEqual(data["diagnostics"]["notes_orders"], [
            {"id": "1-1", "kind": "questions", "note": "keep default but verify timing"},
        ])

    def test_read_ap_intent_unanswered_first_with_note_stays_open_and_unanswered(self):
        rpath, round_ = self.round_with()
        apath = self.answer_for(
            round_,
            "#1-4 a question that decides the design?",
            "  → 아직 안 정함",
            "  덧붙임: decide after trial",
            count=1,
        )
        status, out, err = run("read", "--format", "ap-intent", "--by", "req-by-1", rpath, apath)
        self.assertEqual(status, 0, err)
        data = json.loads(out)
        self.assertEqual(data["sync"]["questions"][3]["answer"], "")
        self.assertNotIn("answers", data["sync"])
        self.assertEqual(data["diagnostics"]["open_first"], ["1-4"])
        self.assertFalse(data["diagnostics"]["ready_to_assume"])
        self.assertEqual(data["diagnostics"]["notes_orders"], [
            {"id": "1-4", "kind": "questions", "note": "decide after trial"},
        ])

    def test_read_ap_intent_clamps_long_korean_owner_answer_to_600_utf8_bytes(self):
        rpath, round_ = self.round_with()
        long_note = "한글테스트문장" * 60  # 1260 bytes
        apath = self.answer_for(
            round_,
            "#1-1 a question with options?",
            "  → (2) other",
            f"  덧붙임: {long_note}",
            count=1,
        )
        status, out, err = run("read", "--format", "ap-intent", "--by", "req-by-1", rpath, apath)
        self.assertEqual(status, 0, err)
        data = json.loads(out)
        ans = data["sync"]["answers"][0]["answer"]
        encoded = ans.encode("utf-8")
        self.assertLessEqual(len(encoded), 600)
        self.assertTrue(ans.endswith("..."))
        self.assertEqual(encoded.decode("utf-8"), ans)

    def test_read_ap_intent_legacy_id_refuses_without_intent_override_and_passes_with_override(self):
        rpath, round_ = self.round_with(lambda r: r.update(id="Legacy_Bad_ID"))
        apath = self.answer_for(round_, "#1-4 x", "  → (1) this", count=1)
        status, out, err = run("read", "--format", "ap-intent", rpath, apath)
        self.assertEqual((status, out), (1, ""))
        self.assertIn("id_not_intent_key@round: Legacy_Bad_ID", err)

        status2, out2, err2 = run("read", "--format", "ap-intent", "--intent", "fixed-intent-key", rpath, apath)
        self.assertEqual(status2, 0, err2)
        self.assertEqual(json.loads(out2)["sync"]["intent"], "fixed-intent-key")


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
