"""Tests of the way of an interview round into the store: `interview settle`, `criterion` and `thread` of
content/skills/interview/scripts/interview, on a scratch directory store with ontology/work.schema.json as it is.
Everybody and everything in the rounds is invented: two people who open a tea room.
They need the `ont` that `check` found or built (ONT_BIN, else the one on PATH), so `check` runs them after the build, in its tail.
Run: ONT_BIN=<ont> python3 -I -B -m unittest discover -s ci -p 'test_interview_settle.py'
"""
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SCRIPT = ROOT / "content/skills/interview/scripts/interview"
SCHEMA = ROOT / "ontology/work.schema.json"
ONT = os.environ.get("ONT_BIN") or shutil.which("ont") or ""
LOADER = importlib.machinery.SourceFileLoader("interview_script", str(SCRIPT))
MODULE = importlib.util.module_from_spec(importlib.util.spec_from_loader("interview_script", LOADER))
LOADER.exec_module(MODULE)
ENV = {**{k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE", "ONT_BIN")}, "CLAUDE_CODE_SESSION_ID": "0a1b2c3d-invented"}
INTENT = "tea-room"
SCRATCH = None
WHOLE = {"id": INTENT, "title": "The tea room"}
NONE = "이 중에 없음, 제 말이 답입니다"  # what the page copies when he takes none of the options


def setUpModule():
    global SCRATCH
    assert ONT and os.access(ONT, os.X_OK), "ONT_BIN names no executable `ont`, and none is on PATH"
    SCRATCH = Path(tempfile.mkdtemp(prefix="interview-settle."))
    empty = SCRATCH / "empty"
    empty.mkdir(mode=0o700)
    (empty / "roles.json").write_text(json.dumps({"principals": {"uid:0": ["lead"], f"uid:{os.geteuid()}": ["lead"]}}), encoding="utf-8")
    done = subprocess.run([ONT, "--sql-store", str(empty), "schema", "install", str(SCHEMA)], capture_output=True, text=True, env=ENV, timeout=120)
    assert done.returncode == 0, done.stdout


def tearDownModule():
    if SCRATCH:
        shutil.rmtree(SCRATCH, ignore_errors=True)


def question(key, ask, options, default, **other):
    return {"id": key, "group": "The room", "ask": ask, "why": f"why {key}", "options": options, "default": default, **other}


def tea_round(number=1, **other):
    return {**WHOLE, "round": number, "questions": [
        question("Q1", "Do we write the opening hours on the door?", ["yes, one line", "no"], 0),
        question("Q2", "Which teas do we start with?", ["green", "black", "barley"], [0, 2], many=True),
        question("Q3", "Who pours?", ["we", "the guest"], 1, first=True),
        {"id": "Q4", "group": "The room", "ask": "What do we call it?", "why": "the sign", "default": "Tea Room"},
    ], "proposals": [{"id": "P1", "name": "A shelf of cups to borrow", "text": "nobody drinks from paper"}],
        "criteria": [{"id": "C1", "text": "A guest finds the door alone", "pass": "she walks in", "fail": "she calls us", "use_action": "work:record_request"},
                     {"id": "C2", "text": "No cup is ever chipped", "pass": "all whole", "fail": "one chipped"}], **other}


def pasted(round_, *changed, whole="", who=None, tail=(), old=False, before="", after=""):
    """The text that assets/answers.js copies (ci/test_interview.py holds the two together); old: before the press was kept."""
    items = [item for kind in ("questions", "proposals", "criteria") for item in round_[kind] if not who or who in MODULE.asked_of(round_, item)]
    lines = [f"{before}[인터뷰 답] {round_['id']} 라운드 {round_['round']} 판 {MODULE.digest_of(round_)}",
             f"전체 {len(items)}개 중 {'고르거나' if old else '누르거나'} 덧붙인 것 {len(changed)}개. 나머지는 추천대로 두었습니다."]
    lines += [f"[답한 사람] {who}"] if who else []
    for key, value, *note in changed:
        lines += [f"#{key} the title", f"  → {value}"] + [f"  덧붙임: {words}" for words in note]
    lines += ["#all", f"  덧붙임: {whole}"] if whole else []
    return "\n".join([*lines, *tail, "[답 끝]" + after])


class Settle(unittest.TestCase):
    def setUp(self):
        self.dir = Path(tempfile.mkdtemp(dir=SCRATCH))
        self.place = self.dir / "store"
        shutil.copytree(SCRATCH / "empty", self.place)
        self.store = MODULE.Store(str(self.place))
        os.environ["ONT_BIN"] = ONT
        self.minute = 0
        self.first = self.request("the first word", kind="order")
        self.apply("draft_intent", intent=self.ref("intent", INTENT), origin=self.ref("request", self.first), outcome="A tea room", first_user="guests")

    def ref(self, object_type, key):
        return {"object_type": object_type, "namespace": {"account": "root", "instance": "vps://palantirkc"}, "native_key": key}

    def apply(self, action, **parameters):
        self.minute += 1
        return self.store.call(["action", "apply"], {"action_type": action, "request_id": f"t-{self.minute}", "parameters": parameters})

    def request(self, words, kind="answer"):
        made = self.apply("record_request", words=words, words_verified=True, reading=words, kind=kind, topic="tea", said_at=f"2026-06-01T10:{self.minute:02}:00Z")
        return made["edits"][0]["id"]["native_key"]

    def settle(self, round_, text, readings=None, request=None, *options, env=None, fails=False, script=SCRIPT, page=True, beside=None):
        """Through the command, as the Lead runs it. Answers what it printed. page: False, or what the page holds beside its wording."""
        (self.dir / "r.json").write_text(json.dumps(round_), encoding="utf-8")
        (self.dir / "r.html").unlink(missing_ok=True)
        if page:
            (self.dir / "r.html").write_text(MODULE.page(MODULE.spoken(round_), MODULE.MARKER) + ("" if page is True else f"\n{page}"), encoding="utf-8")
        if beside is not None:
            (self.dir / "b.json").write_text(json.dumps(beside), encoding="utf-8")
            options = (*options, "--beside", self.dir / "b.json")
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        (self.dir / "f.json").write_text(json.dumps(readings or {}), encoding="utf-8")
        request = request or self.request("a pasted answer")
        done = subprocess.run([sys.executable, "-I", "-B", str(script), "settle", self.dir / "r.json", self.dir / "a.txt", "--readings", self.dir / "f.json", "--read-by", "a test",
                               "--request", request, "--store", self.place, *options], capture_output=True, text=True, env={**ENV, "ONT_BIN": ONT, **(env or {})}, timeout=120)
        self.assertEqual(done.returncode, 1 if fails else 0, done.stdout + done.stderr)
        return done.stderr if fails else done.stdout

    def rows(self, *keys):
        found = self.store.search("question", {"eq": ["class", "decision"]})
        rows = {key.removeprefix(INTENT + "-"): {name: MODULE.plain(value) for name, value in row["fields"].items()} for key, row in found.items()}
        return [rows[key] for key in keys] if keys else rows

    def states(self):
        return {key: row["state"] for key, row in self.rows().items()}

    def open(self):
        return {row["question"].removeprefix(INTENT + "-") for row in json.loads(subprocess.run(
            [ONT, "--sql-store", str(self.place), "fn", "sql_open_questions", "to=user"], capture_output=True, text=True, env={**ENV, "ONT_ROLE": "lead"}, timeout=60).stdout)["answer"]}

    def criteria(self):
        return {MODULE.plain(row["fields"].get("questions"))[0].removeprefix(INTENT + "-"): row for row in self.store.search("criterion", {"in": ["state", ["open", "pass", "fail"]]}).values()}

    def changes(self):
        """How many actions the store has applied."""
        with sqlite3.connect(self.place / "work.sqlite") as db:
            return db.execute("select count(*) from action_log").fetchone()[0]

    # Decisions 1, 2 and 3: what is kept of an item, and its state.
    # spec: specs/ap/interview.md#R12
    # spec: specs/ap/interview.md#R13
    def test_each_item_is_one_question_with_all_that_he_saw_and_chose(self):
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("P1", "빼기"), ("C2", "이상함", "cups chip"), whole="I like it", tail=["[꼭 답할 것 중 남음] Q3"]),
                          {"C2": "same: as he chose", "all": "same: as he chose"})
        self.assertEqual(self.states(), {"r1-Q1": "answered", "r1-Q2": "assumed", "r1-Q3": "open", "r1-Q4": "assumed", "r1-P1": "answered", "r1-C1": "assumed",
                                         "r1-C2": "answered", "r1-all": "answered"}, out)
        q1, q2, q3, whole = self.rows("r1-Q1", "r1-Q2", "r1-Q3", "r1-all")
        self.assertEqual({k: q1[k] for k in ("text", "options", "choice", "pressed", "answer", "round", "item_kind", "asked", "said_by", "seen", "default_answer", "to", "class", "intent")},
                         {"text": "Do we write the opening hours on the door?", "options": ["yes, one line", "no"], "choice": ["no"], "pressed": "yes", "answer": "no", "round": 1,
                          "item_kind": "question", "asked": "user", "said_by": "user", "seen": ["왜 묻나: why Q1"], "default_answer": "yes, one line", "to": "user", "class": "decision", "intent": INTENT})
        self.assertEqual((q2["choice"], q2["pressed"], q2.get("answer")), (["green", "barley"], "no", None))
        self.assertEqual((q3.get("choice"), q3["seen"][-1], q3["default_answer"]), (None, "보여 드리지 않은 것: 추천", "the guest"))
        self.assertEqual((whole["item_kind"], whole["reason"], whole["answer"]), ("whole", "I like it", "I like it"))
        self.assertEqual(self.open(), {"r1-Q3"})
        self.assertEqual({row["answered_at"] for row in self.rows().values()}, {self.store.one("request", q1["answered_by_request"])["fields"]["said_at"]})

    # spec: specs/ap/interview.md#R9
    # spec: specs/ap/interview.md#R13
    # spec: specs/ap/interview.md#R18
    def test_a_default_he_never_pressed_with_words_against_it_stays_open_until_it_is_asked_again_and_answered(self):
        said = "do not write that line"
        for old in (True, False):
            with self.subTest(old=old):
                round_ = tea_round(1 if old else 2)
                text = pasted(round_, ("Q1", "(1) yes, one line" if old else "안 누름, 추천은 (1) yes, one line", said), old=old)
                out = self.settle(round_, text, {"Q1": "differs: the default writes the line, he forbids it"})
                row, = self.rows(f"r{round_['round']}-Q1")
                self.assertEqual((row["state"], row["pressed"], row["choice"], row["reason"], row.get("answer")),
                                 ("open", "not_known" if old else "no", ["yes, one line"], said, None), out)
                self.assertIn("he forbids it", row["differs"])
        again = {**tea_round(3), "questions": [question("Q1", "So no hours on the door?", ["none", "a small card"], 0, again_of="r2-Q1", first=True)], "proposals": [], "criteria": []}
        self.settle(again, pasted(again, tail=["[꼭 답할 것 중 남음] Q1"]))
        self.assertLessEqual({"r1-Q1", "r2-Q1", "r3-Q1"}, self.open())
        out = self.settle(again, pasted(again, ("Q1", "(1) none")))
        self.assertEqual([row["state"] for row in self.rows("r1-Q1", "r2-Q1", "r3-Q1")], ["open", "replaced", "answered"], out)
        self.assertEqual(self.rows("r3-Q1")[0]["again_of"], f"{INTENT}-r2-Q1")
        self.assertIn(f"Asked again, the later one holds:\n- {INTENT}-r2-Q1", out)
        # The earlier paste comes once more: what a later round closed stays closed.
        out = self.settle(tea_round(2), pasted(tea_round(2), ("Q1", "(1) yes, one line")))
        self.assertEqual(self.rows("r2-Q1")[0]["state"], "replaced", out)
        self.assertIn(f"Left alone, a later round answered them:\n- {INTENT}-r2-Q1", out)

    # spec: specs/ap/interview.md#R18
    def test_an_item_asked_again_needs_the_earlier_one_in_the_store(self):
        again = {**tea_round(3), "questions": [question("Q1", "So?", ["a", "b"], 0, again_of="r2-Q1")], "proposals": [], "criteria": []}
        before = self.changes()
        self.assertIn(f"again_unknown@{INTENT}-r3-Q1", self.settle(again, pasted(again, ("Q1", "(1) a")), fails=True))
        self.assertEqual(self.changes(), before + 1)  # the request alone

    # Decision 4: every word is read by somebody.
    # spec: specs/ap/interview.md#R14
    def test_words_without_a_reading_are_refused_and_nothing_is_written(self):
        text = pasted(tea_round(), ("Q1", "(2) no", "ever"), ("Q4", '= "The Kettle"'), whole="good", tail=["also this"])
        before = self.changes()
        err = self.settle(tea_round(), text, {"Q2": "same: as he chose"}, fails=True)
        for line in ("reading_missing@Q1: → no (pressed: yes); his words: ever", 'reading_missing@Q4: → "The Kettle" (pressed: yes); his words: the answer itself',
                     "reading_missing@all: his words: good also this", "reading_without_words@Q2"):
            self.assertIn(line, err)
        self.assertIn("reading_malformed@Q1", self.settle(tea_round(), text, {"Q1": "agrees", "Q4": "same: as he chose", "all": "same: as he chose"}, fails=True))
        self.assertIn("reading_impossible@Q3", self.settle(tea_round(), pasted(tea_round(), ("Q3", "아직 안 정함", "hm")), {"Q3": "same: as he chose"}, fails=True))
        self.assertEqual((self.rows(), self.changes()), ({}, before + 3))

    # spec: specs/ap/interview.md#R15
    def test_a_proposal_taken_out_with_an_order_in_its_note_names_the_request_of_the_order(self):
        text = pasted(tea_round(), ("P1", "빼기", "buy forty cups instead"))
        paste = self.request("a pasted answer")
        self.assertIn(f"adds_itself@{paste}", self.settle(tea_round(), text, {"P1": f"adds: {paste}"}, paste, fails=True))
        self.assertIn("request_unknown@act-rq-none", self.settle(tea_round(), text, {"P1": "adds: act-rq-none"}, paste, fails=True))
        order = self.request("buy forty cups instead", kind="order")
        self.settle(tea_round(), text, {"P1": f"adds: {order}"}, paste)
        row, = self.rows("r1-P1")
        self.assertEqual((row["state"], row["choice"], row["reason"], row["adds"], row["answered_by_request"]), ("answered", ["빼기"], "buy forty cups instead", [order], paste))

    # spec: specs/ap/interview.md#R13
    def test_an_order_beside_a_default_that_he_left_alone_does_not_make_the_default_his(self):
        order = self.request("paint the door", kind="order")
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "안 누름, 추천은 (1) yes, one line", "paint the door")), {"Q1": f"adds: {order}"})
        row, = self.rows("r1-Q1")
        self.assertEqual((row["state"], row["pressed"], row["adds"], row["reason"]), ("assumed", "no", [order], "paint the door"))

    # spec: specs/ap/interview.md#R14
    def test_a_free_answer_is_kept_word_for_word_once_it_is_read(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q4", '= "The Kettle, and paint it blue"')), {"Q4": "differs: a name and an order in one"})
        row, = self.rows("r1-Q4")
        self.assertEqual((row["state"], row["choice"], row.get("options")), ("open", ["The Kettle, and paint it blue"], None))
        self.settle(tea_round(), pasted(tea_round(), ("Q4", '= "The Kettle"')), {"Q4": "same: as he chose"})
        row, = self.rows("r1-Q4")
        self.assertEqual((row["state"], row["answer"], row.get("differs")), ("answered", "The Kettle", None))

    # spec: specs/ap/interview.md#R12
    def test_a_question_with_several_options_keeps_them_apart(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q2", "(2,3) black / barley")))
        row, = self.rows("r1-Q2")
        self.assertEqual((row["options"], row["choice"], row["answer"]), (["green", "black", "barley"], ["black", "barley"], "black / barley"))

    # spec: specs/ap/interview.md#R11
    def test_words_behind_the_open_items_on_the_whole_and_around_the_paste_are_not_lost(self):
        text = pasted(tea_round(), whole="make it warm", tail=["[꼭 답할 것 중 남음] Q3", "#look like a cave"], before="here it is\n", after="\nthanks")
        out = self.settle(tea_round(), text, {"all": "same: as he chose"})
        row, = self.rows("r1-all")
        self.assertEqual(row["reason"], "make it warm #look like a cave")
        self.assertIn("- words outside the copied text: here it is\n- words outside the copied text: thanks", out)

    # spec: specs/ap/interview.md#R20
    def test_a_field_of_the_round_file_that_the_table_does_not_know_is_named(self):
        round_ = tea_round()
        round_["questions"][0]["sound"] = "a bell"
        self.assertIn("Not carried:\n- field sound of the round file", self.settle(round_, pasted(round_)))

    # Decision 5: the same paste, a corrected one, a run that broke.
    # spec: specs/ap/interview.md#R16
    def test_the_same_paste_twice_changes_nothing(self):
        text, paste = pasted(tea_round(), ("Q1", "(2) no"), ("C1", "맞음")), self.request("a pasted answer")
        self.assertIn("7 items of round 1; 7 written, 0 stood already", self.settle(tea_round(), text, None, paste))
        for request in (paste, self.request("pasted once more")):
            before = self.changes()
            self.assertIn("7 items of round 1; 0 written, 7 stood already", self.settle(tea_round(), text, None, request))
            self.assertEqual(self.changes(), before)

    # spec: specs/ap/interview.md#R17
    def test_a_corrected_paste_changes_the_corrected_item_alone_and_names_its_criterion(self):
        one, two = self.request("a pasted answer"), self.request("corrected")
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("C2", "맞음")), None, one)
        before, revisions = self.rows(), {k: r["revision"] for k, r in self.store.search("question", {"eq": ["class", "decision"]}).items()}
        self.assertEqual(set(self.criteria()), {"r1-C1", "r1-C2"})
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("C2", "이상함")), None, two)
        after = {k: r["revision"] for k, r in self.store.search("question", {"eq": ["class", "decision"]}).items()}
        self.assertEqual({k for k in after if after[k] != revisions[k]}, {f"{INTENT}-r1-C2"})
        self.assertEqual((self.rows("r1-C2")[0]["choice"], self.rows("r1-C2")[0]["asked_at"]), (["이상함"], before["r1-C2"]["asked_at"]))
        self.assertRegex(out, r"Criteria to waive, by his word:\n- \S+ came from tea-room-r1-C2, whose answer was replaced: No cup is ever chipped")
        # The first paste does not come back over the second; the same words sent anew do.
        self.assertIn(f"older_paste@{one}: {two}", self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("C2", "맞음")), None, one, fails=True))
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("C2", "맞음")))
        self.assertEqual(self.rows("r1-C2")[0]["choice"], ["맞음"])
        self.assertEqual(len(self.store.search("criterion", {"eq": ["state", "open"]})), 2)

    # spec: specs/ap/interview.md#R16
    def test_a_run_that_breaks_half_way_goes_on_where_it_stopped(self):
        many = [question(f"N{n}", f"Number {n}?", ["a", "b"], 0) for n in range(120)]
        round_ = {**tea_round(), "questions": many}
        text, paste = pasted(round_, *[(f"N{n}", "(2) b") for n in range(0, 120, 2)]), self.request("a pasted answer")
        breaks = self.dir / "ont"
        breaks.write_text(f'#!/bin/sh\ncase "$*" in *batch*) echo x >> {self.dir}/calls; [ "$(wc -l < {self.dir}/calls)" -ne 2 ] || exit 70;; esac\nexec {ONT} "$@"\n', encoding="utf-8")
        breaks.chmod(0o755)
        self.assertIn("store_unreadable@action: exit 70", self.settle(round_, text, None, paste, env={"ONT_BIN": str(breaks)}, fails=True))
        self.assertEqual((len(self.rows()), self.criteria()), (MODULE.BATCH, {}))
        out = self.settle(round_, text, None, paste)
        self.assertIn(f"123 items of round 1; {123 - MODULE.BATCH} written, {MODULE.BATCH} stood already", out)
        self.assertEqual((len(self.rows()), set(self.criteria())), (123, {"r1-C1", "r1-C2"}))
        before = self.changes()
        self.settle(round_, text, None, paste)
        self.assertEqual(self.changes(), before)

    # spec: specs/ap/interview.md#R21
    def test_a_dry_run_says_all_and_writes_nothing(self):
        paste = self.request("a pasted answer")
        before = self.changes()
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")), None, paste, "--dry-run")
        self.assertIn("7 would be written", out)
        self.assertIn(f"{INTENT}-r1-C1: A guest finds the door alone (assumed", out)
        self.assertEqual((self.rows(), self.changes()), ({}, before))

    # Decision 1: an item for two people.
    # spec: specs/ap/interview.md#R19
    def test_an_item_for_two_people_is_two_rows_and_is_decided_when_they_answer_alike(self):
        round_ = tea_round(people={"owner": "the owner", "second": "the other one"})
        round_["questions"][1]["asked"] = "owner"
        self.assertIn("answerer_unknown@answer", self.settle(round_, pasted(round_, ("Q1", "(1) yes, one line")), fails=True))
        out = self.settle(round_, pasted(round_, ("Q1", "(1) yes, one line"), ("C1", "맞음"), who="owner"))
        self.assertIn(f"Waits for the other one:\n- {INTENT}-r1-C1: {INTENT}-r1-C1-second", out)
        self.assertEqual(self.criteria(), {})
        self.assertIn("not_asked_of@Q2", self.settle(round_, pasted(round_, ("Q2", "(1) green"), who="owner").replace("owner", "second").replace("전체 7", "전체 6"), fails=True))
        self.settle(round_, pasted(round_, ("Q1", "(2) no", "it looks poor"), ("C1", "맞음"), who="second"), {"Q1": "same: as he chose"})
        owner, second = self.rows("r1-Q1-owner", "r1-Q1-second")
        self.assertEqual((owner["state"], owner["choice"], owner["said_by"], owner.get("reason")), ("answered", ["yes, one line"], "owner", None))
        self.assertEqual((second["state"], second["choice"], second["reason"]), ("open", ["no"], "it looks poor"))
        self.assertEqual(second["differs"], "two people answered unlike: owner: yes, one line; second: no")
        self.assertIn("r1-Q1-second", self.open())
        self.assertNotIn("r1-Q2-owner", self.rows())
        self.assertEqual(set(self.criteria()), {"r1-C1-owner", "r1-C2-owner"})
        # The owner comes round to the other answer: both rows are decided, and only they change.
        out = self.settle(round_, pasted(round_, ("Q1", "(2) no"), ("C1", "맞음"), who="owner"))
        self.assertEqual([self.rows("r1-Q1-second")[0][name] for name in ("answered_at", "answered_by_request")], [second[name] for name in ("answered_at", "answered_by_request")])
        self.assertEqual([row["state"] for row in self.rows("r1-Q1-owner", "r1-Q1-second")], ["answered", "answered"], out)
        self.assertEqual(self.rows("r1-Q1-second")[0]["reason"], "it looks poor")

    # spec: specs/ap/interview.md#R18
    # spec: specs/ap/interview.md#R19
    def test_two_people_who_answered_unlike_are_asked_again_together(self):
        people = {"owner": "the owner", "second": "the other one"}
        round_ = {**tea_round(people=people), "questions": [question("Q1", "Blue?", ["blue", "red"], 0)], "proposals": [], "criteria": []}
        again = {**tea_round(2, people=people), "questions": [question("Q1", "Then green?", ["green", "red"], 0, again_of="r1-Q1")], "proposals": [], "criteria": []}
        for who, pick in (("owner", "(1) blue"), ("second", "(2) red")):
            self.settle(round_, pasted(round_, ("Q1", pick), who=who))
        for who in people:
            self.settle(again, pasted(again, ("Q1", "(1) green"), who=who))
        self.assertEqual(self.states(), {"r1-Q1-owner": "replaced", "r1-Q1-second": "replaced", "r2-Q1-owner": "answered", "r2-Q1-second": "answered"})
        self.assertEqual(self.open(), set())

    # Decision 7: from the answer to the criterion.
    # spec: specs/ap/interview.md#R22
    def test_agreed_and_untouched_criteria_are_made_from_their_cases_and_old_rounds_make_none(self):
        out = self.settle(tea_round(), pasted(tea_round(), ("C2", "맞음")))
        made = self.criteria()
        self.assertEqual(set(made), {"r1-C1", "r1-C2"})
        self.assertEqual({k: made["r1-C1"]["fields"][k] for k in ("statement", "check", "use_action")},
                         {"statement": "A guest finds the door alone", "check": "passes: she walks in\nfails: she calls us", "use_action": "work:record_request"})
        self.assertIn("r1-C1: A guest finds the door alone (assumed: he left it alone)", out)
        out = self.settle(tea_round(5), pasted(tea_round(5), ("C2", "맞음"), old=True))
        self.assertIn("none: this page is from before the press was kept; 2 agreed or untouched criteria", out)
        self.assertEqual(len(self.criteria()), 2)

    def command(self, *words, fails=False):
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *map(str, words), "--store", str(self.place)], capture_output=True, text=True, env={**ENV, "ONT_BIN": ONT}, timeout=60)
        self.assertEqual(done.returncode, 1 if fails else 0, done.stderr)
        return done.stderr if fails else done.stdout

    # spec: specs/ap/interview.md#R23
    def test_a_lead_draws_a_criterion_from_any_decided_answer(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")))
        words = ("criterion", f"{INTENT}-r1-Q1", "--statement", "The door is bare", "--check", "look at it")
        self.assertIn("applied", self.command(*words))
        self.assertIn("already_applied", self.command(*words))
        self.assertIn("question_not_decided", self.command("criterion", f"{INTENT}-r1-Q3", "--statement", "We pour", "--check", "look", fails=True))
        self.assertIn("use_malformed", self.command(*words, "--use", "the door", fails=True))

    # Decision 8: from the criterion to its use, read from the log and never stored.
    # spec: specs/ap/interview.md#R24
    def test_the_thread_shows_answer_criterion_and_use_and_says_that_changes_are_not_recorded(self):
        self.settle(tea_round(), pasted(tea_round(), ("C1", "맞음", "yes please")), {"C1": "same: as he chose"})
        key = self.criteria()["r1-C1"]["id"]["native_key"]
        before = self.changes()
        out = self.command("thread", f"{INTENT}-r1-C1")
        self.assertEqual(self.changes(), before)
        for line in (f"{INTENT}-r1-C1: answered", "choice: 맞음", "reason: yes please", f"criterion {key}: open", "change: not recorded yet; changes and their installation are shown here once a review names the criteria"):
            self.assertIn(line, out)
        self.assertRegex(out, r"use: work:record_request, (never|\d+ times) since the criterion was added \(20\S+Z\)")
        self.request("one act of use more")
        later = self.command("thread", f"{INTENT}-r1-C1")
        self.assertEqual(self.times(later), self.times(out) + 1)
        self.assertRegex(later, r" times since the criterion was added \(20\S+Z\): first 20\S+Z, last 20\S+Z")

    def times(self, thread):
        found = re.search(r"use: \S+, (never|\d+) ", thread)[1]
        return 0 if found == "never" else int(found)


    # What a fresh look found on 2027-01-01 (DESIGN-B-3); each of these failed on the head before.
    # spec: specs/ap/interview.md#R27
    # spec: specs/ap/interview.md#R25
    def test_an_open_item_answered_in_the_pane_shows_his_choice_and_never_the_option_he_refused(self):
        said = "do not write that line"
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line", said), old=True), {"Q1": "differs: the default writes the line, he forbids it"})
        before, later = self.rows(), self.request("leave the door bare")
        with self.assertRaises(MODULE.Refused) as refused:
            self.apply("answer_question", question=self.ref("question", f"{INTENT}-r1-Q1"), answer="no line", by=self.ref("request", later))
        self.assertIn("item_of_a_round", str(refused.exception))
        self.assertEqual(self.rows(), before)
        out = self.settle(tea_round(), "leave the door bare", {"Q1": {"choice": "(2)", "reading": "same: nothing is written on the door"}}, later, page=False)
        row, = self.rows("r1-Q1")
        self.assertEqual(row["given"], before["r1-Q1"]["given"])  # the page has moved since; the row still leads to it
        self.assertEqual((row["state"], row["choice"], row["answer"], row.get("differs"), row["pressed"], row["reason"], row["answered_by_request"]),
                         ("answered", ["no"], "no", None, "typed", "leave the door bare", later), out)
        self.assertEqual({k: v for k, v in self.rows().items() if k != "r1-Q1"}, {k: v for k, v in before.items() if k != "r1-Q1"})
        thread = self.command("thread", f"{INTENT}-r1-Q1")
        self.assertIn("choice: no\n", thread)
        self.assertNotIn("choice: yes, one line", thread)
        self.assertIn(f"older_paste", self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line", said), old=True), {"Q1": "same: again"}, self.first, fails=True))

    # spec: specs/ap/interview.md#R27
    def test_a_round_asked_by_message_is_settled_from_his_typed_words(self):
        message = "1 no. And the teas as you say.\nThe name: The Kettle"
        word = self.request(message)
        named = {"Q1": {"choice": "(2)", "words": "1 no.", "reading": "same: no hours on the door"}, "Q2": "left alone",
                 "Q4": {"choice": '= "The Kettle"', "words": "The name: The Kettle", "reading": "same: that is the name"}}
        before = self.changes()
        err = self.settle(tea_round(), message, {**named, "Q4": {**named["Q4"], "words": "The name: The Cup"}}, word, fails=True)
        self.assertIn("words_not_his@Q4", err)
        self.assertIn("words_not_his@Q1", self.settle(tea_round(), message + " 1 yes.", {**named, "Q1": {**named["Q1"], "words": "1 yes."}}, word, fails=True))
        self.assertIn("words_missing@Q1", self.settle(tea_round(), message, {**named, "Q1": {"choice": "(2)", "reading": "same: no"}}, word, fails=True))
        self.assertIn("unknown_item@Q9", self.settle(tea_round(), message, {**named, "Q9": "left alone"}, word, fails=True))
        self.assertEqual(self.changes(), before)
        out = self.settle(tea_round(), message, named, word)
        self.assertEqual(self.states(), {"r1-Q1": "answered", "r1-Q2": "assumed", "r1-Q4": "answered"})
        self.assertIn("Not named, left as they stand:\n- Q3, P1, C1, C2", out)
        self.assertEqual([row["reason"] for row in self.rows("r1-Q1", "r1-Q4")], ["1 no.", "The name: The Kettle"])

    # spec: specs/ap/interview.md#R28
    def test_a_question_about_a_picture_leads_to_the_page_and_says_what_each_option_meant(self):
        round_ = tea_round()
        round_["questions"] = [question("Q1", "Which front?", ["the first picture", "the second picture"], 0, shows=["a blue door", "a red door"], because="blue is seen from afar")]
        self.settle(round_, pasted(round_, ("Q1", "(2) the second picture")))
        row, = self.rows("r1-Q1")
        self.assertEqual(row["seen"], ["왜 묻나: why Q1", "고르면: a blue door / a red door", "추천하는 까닭: blue is seen from afar"])
        page, file = (f"{path} sha256:{hashlib.sha256(path.read_bytes()).hexdigest()}" for path in (self.dir / "r.html", self.dir / "r.json"))
        self.assertEqual(row["given"], [page, f"{file} wording:{MODULE.digest_of(round_)}", "shown: copied"])
        other = self.dir / "other.html"
        other.write_text("a page of another wording", encoding="utf-8")
        self.assertIn("page_of_another_wording", self.settle(round_, pasted(round_), None, None, "--page", other, fails=True))
        self.assertIn("page_missing", self.settle(round_, pasted(round_), None, None, "--page", self.dir / "none.html", fails=True))

    # spec: specs/ap/interview.md#R29
    def test_what_he_never_had_on_the_screen_is_marked_and_makes_no_criterion(self):
        out = self.settle(tea_round(), pasted(tea_round(), tail=["[꼭 답할 것 중 남음] Q3", "[화면에서 보지 않음] Q3 Q4 C1"]))
        self.assertEqual({key: (row["state"], row["pressed"]) for key, row in self.rows().items() if key in ("r1-Q2", "r1-Q3", "r1-Q4", "r1-C1", "r1-C2")},
                         {"r1-Q2": ("assumed", "no"), "r1-Q3": ("open", "not_seen"), "r1-Q4": ("assumed", "not_seen"), "r1-C1": ("assumed", "not_seen"), "r1-C2": ("assumed", "no")})
        self.assertEqual(set(self.criteria()), {"r1-C2"})
        self.assertIn(f"Never on his screen, ask again what the design rests on:\n- {INTENT}-r1-C1\n- {INTENT}-r1-Q3\n- {INTENT}-r1-Q4", out)
        self.assertIn("he never had it on his screen", self.command("thread", f"{INTENT}-r1-Q4"))
        self.assertIn("question_not_decided", self.command("criterion", f"{INTENT}-r1-Q4", "--statement", "It is called so", "--check", "look", fails=True))

    # spec: specs/ap/interview.md#R30
    def test_his_words_can_make_a_question_pointless_and_nothing_else_withdraws_it(self):
        drop = pasted(tea_round(), ("Q3", "아직 안 정함", "nobody pours, there is a tap"))
        self.assertIn("r1-Q3", self.settle(tea_round(), pasted(tea_round(), tail=["[꼭 답할 것 중 남음] Q3"])))
        self.assertIn("r1-Q3", self.open())
        out = self.settle(tea_round(), drop, {"Q3": "drops: there is no pouring"})
        row, = self.rows("r1-Q3")
        self.assertEqual((row["state"], row["reason"], row["reading"], row.get("choice")), ("withdrawn", "nobody pours, there is a tap", "there is no pouring", None), out)
        self.assertNotIn("r1-Q3", self.open())
        with self.assertRaises(MODULE.Refused) as refused:
            self.apply("settle_question", question=self.ref("question", f"{INTENT}-r1-Q3"), intent=self.ref("intent", INTENT), **{"from": "interview"}, text="Who pours?", round=1,
                       item_kind="question", state="withdrawn", asked_at="2026-06-01T10:00:00Z", answered_by_request=self.ref("request", self.first))
        self.assertIn("dropped_without_his_words", str(refused.exception))
        self.settle(tea_round(), pasted(tea_round(), ("Q3", "(1) we")))  # a wrong reading can be put right
        self.assertEqual(self.states()["r1-Q3"], "answered")

    # spec: specs/ap/interview.md#R18
    def test_an_item_asked_again_and_left_alone_replaces_the_earlier_one_once_he_saw_it(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line", "no line"), old=True), {"Q1": "differs: he forbids it"})
        again = {**tea_round(2), "questions": [question("Q1", "So no hours on the door?", ["none", "a small card"], 0, again_of="r1-Q1")], "proposals": [], "criteria": []}
        self.settle(again, pasted(again, tail=["[화면에서 보지 않음] Q1"]))
        self.assertEqual([row["state"] for row in self.rows("r1-Q1", "r2-Q1")], ["open", "assumed"])
        self.settle(again, pasted(again))
        self.assertEqual([row["state"] for row in self.rows("r1-Q1", "r2-Q1")], ["replaced", "assumed"])
        self.assertEqual(self.open() & {"r1-Q1", "r2-Q1"}, set())

    # spec: specs/ap/interview.md#R31
    def test_one_criterion_rests_on_several_items_and_only_gains_more(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("P1", "넣기"), tail=["[꼭 답할 것 중 남음] Q3"]))
        q1, q2, p1, q3 = (f"{INTENT}-r1-{item}" for item in ("Q1", "Q2", "P1", "Q3"))
        old = self.apply("add_criterion", intent=self.ref("intent", INTENT), statement="As R1-Q1 says, the door is bare", check="look at it")["edits"][0]["id"]["native_key"]
        self.assertIn("no criterion rests on this answer", self.command("thread", q1))
        self.command("criterion", q1, q2, "--add-to", old)
        self.command("criterion", p1, "--add-to", old)
        for key in (q1, q2, p1):
            self.assertIn(f"criterion {old}: open", self.command("thread", key))
        kept = self.store.one("criterion", old)["fields"]
        self.assertEqual((MODULE.plain(kept["questions"]), kept["statement"], kept["state"]), ([q1, q2, p1], "As R1-Q1 says, the door is bare", "open"))
        before = self.changes()
        self.assertIn("nothing to add", self.command("criterion", q1, "--add-to", old))
        self.assertEqual(self.changes(), before)
        self.assertIn("question_not_decided", self.command("criterion", q3, "--add-to", old, fails=True))
        refs = lambda *keys: [self.ref("question", key) for key in keys]
        for wrong in (refs(q1, p1), refs(q1, q2, p1, q3), refs(q1, q2, p1, "tea-room-r9-Q1"), []):
            with self.assertRaises(MODULE.Refused) as refused:
                self.apply("add_criterion_questions", criterion=self.ref("criterion", old), questions=wrong)
            self.assertIn("question_not_decided", str(refused.exception))
        self.command("criterion", q1, q2, "--statement", "The door is bare and green tea is served", "--check", "look twice")
        # A correction of one of them names every criterion that rests on it.
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line"), ("P1", "넣기")))
        self.assertEqual(out.count(f"came from {q1}, whose answer was replaced"), 2, out)

    # spec: specs/ap/interview.md#R32
    def test_how_a_short_answer_was_read_is_kept_with_its_reader(self):
        round_ = {**tea_round(), "questions": [question("Q1", "Will others use it later? We think not.", ["yes", "no"], 1)], "proposals": [], "criteria": []}
        text = pasted(round_, ("Q1", "안 누름, 추천은 (2) no", "right"))
        self.assertIn("reading_malformed@Q1", self.settle(round_, text, {"Q1": "same"}, fails=True))
        self.settle(round_, text, {"Q1": "same: right agrees with our no, not with the question"})
        row, = self.rows("r1-Q1")
        self.assertEqual((row["state"], row["reading"], row["read_by"]), ("answered", "right agrees with our no, not with the question", "a test"))
        self.assertIn("reading: right agrees with our no", self.command("thread", f"{INTENT}-r1-Q1"))
        self.assertIn("reader_missing", self.settle(round_, text, {"Q1": "same: as before"}, None, "--read-by", "", fails=True))

    # spec: specs/ap/interview.md#R33
    def test_where_he_departs_from_our_default_is_one_comparison(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line"), ("Q2", "(2) black"), ("P1", "빼기"), ("C1", "맞음"), tail=["[꼭 답할 것 중 남음] Q3"]))
        rows = self.rows()
        self.assertEqual({key: row["default_answer"] for key, row in rows.items()},
                         {"r1-Q1": "yes, one line", "r1-Q2": "green / barley", "r1-Q3": "the guest", "r1-Q4": "Tea Room", "r1-P1": "넣기", "r1-C1": "맞음", "r1-C2": "맞음"})
        self.assertEqual({key for key, row in rows.items() if row["pressed"] == "yes" and row["answer"] != row["default_answer"]}, {"r1-Q2", "r1-P1"})
        self.assertEqual(rows["r1-Q3"]["seen"][-1], "보여 드리지 않은 것: 추천")
        self.assertFalse([line for row in rows.values() for line in row["seen"] if "yes, one line" in line])

    # spec: specs/ap/interview.md#R16
    def test_a_round_with_much_text_goes_in_several_requests(self):
        round_ = {**tea_round(), "questions": [question(f"N{n}", "가" * 300, ["나" * 200, "다" * 200], 0, shows=["라" * 300, "마" * 300], because="바" * 300) for n in range(40)]}
        out = self.settle(round_, pasted(round_, ("N7", f"(2) {'다' * 200}")))
        self.assertIn("43 items of round 1; 43 written, 0 stood already", out)
        self.assertEqual(self.rows("r1-N7")[0]["choice"], ["다" * 200])

    # spec: specs/ap/interview.md#R16
    def test_a_renamed_label_or_another_reader_writes_no_old_row_again(self):
        text, word = pasted(tea_round(), ("Q1", "(2) no", "never")), self.request("a pasted answer")
        self.settle(tea_round(), text, {"Q1": "same: bare"}, word)
        skill = self.dir / "interview"
        shutil.copytree(SCRIPT.parent.parent, skill)
        table = skill / "assets/fields.json"
        table.write_text(table.read_text(encoding="utf-8").replace("왜 묻나", "까닭"), encoding="utf-8")
        before = self.changes()
        out = self.settle(tea_round(), text, {"Q1": "same: bare"}, word, "--read-by", "another", script=skill / "scripts/interview")
        self.assertIn("0 written, 7 stood already", out)
        self.assertEqual(self.changes(), before)

    # What a second fresh look found on 2027-01-01 (DESIGN-B-4); each of these failed on the head before.
    # spec: specs/ap/interview.md#R34
    def test_another_round_under_a_number_that_stands_is_refused_and_the_same_one_is_not(self):
        text, word = pasted(tea_round(), ("Q1", "(2) no"), whole="fine"), self.request("a pasted answer")
        self.settle(tea_round(), text, {"all": "same: content"}, word)
        rows, changes = self.rows(), self.changes()
        other = {**tea_round(), "questions": [question("Q1", "Do we sell cakes?", ["yes", "no"], 0)]}
        elsewhere = {**tea_round(), "questions": [question("K1", "Do we sell cakes?", ["yes", "no"], 0)], "proposals": [], "criteria": []}
        for round_ in (other, elsewhere):
            self.assertIn(f"round_of_another_wording@{INTENT}-r1", self.settle(round_, pasted(round_), None, word, fails=True))
            self.assertIn(f"round_of_another_wording@{INTENT}-r1", self.settle(round_, "a pasted answer", {round_["questions"][0]["id"]: {"choice": "(2)", "reading": "same: no"}}, word, page=False, fails=True))
        page = self.dir / "first.html"
        page.write_text(MODULE.page(tea_round(), MODULE.MARKER), encoding="utf-8")
        reworded = {**tea_round(), "title": "Our tea room", "settled": ["it is small"]}  # a field of the round itself is no wording of an item
        self.assertIn("0 written, 8 stood already", self.settle(reworded, text, {"all": "same: content"}, word, "--page", page, page=False))
        self.assertEqual((self.rows(), self.changes()), (rows, changes))
        with self.assertRaises(MODULE.Refused) as refused:
            self.apply("settle_question", question=self.ref("question", f"{INTENT}-r1-Q1"), intent=self.ref("intent", INTENT), **{"from": "interview"}, text="Do we sell cakes?", round=1,
                       item_kind="question", state="assumed", asked_at="2026-06-01T10:00:00Z", answered_by_request=self.ref("request", word))
        self.assertIn("another_question", str(refused.exception))
        self.assertEqual(self.rows(), rows)

    # spec: specs/ap/interview.md#R18
    # spec: specs/ap/interview.md#R25
    def test_a_default_that_he_left_alone_never_replaces_what_he_decided(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("Q3", "아직 안 정함", "there is a tap"), ("C2", "이상함")), {"Q3": "drops: nobody pours"})
        again = {**tea_round(2), "questions": [question("Q1", "Hours on the door after all?", ["yes, small", "no"], 0, again_of="r1-Q1"), question("Q3", "Who pours on feast days?", ["we", "the guest"], 0, again_of="r1-Q3")],
                 "proposals": [], "criteria": [{"id": "C2", "text": "Hardly a cup is chipped", "pass": "one", "fail": "ten", "again_of": "r1-C2"}]}
        out = self.settle(again, pasted(again))
        self.assertEqual([row["state"] for row in self.rows("r1-Q1", "r1-Q3", "r1-C2", "r2-Q1", "r2-Q3", "r2-C2")], ["answered", "withdrawn", "answered", "assumed", "assumed", "assumed"], out)
        self.assertEqual(self.rows("r2-Q1")[0]["again_of"], f"{INTENT}-r1-Q1")
        self.assertIn(f"- {INTENT}-r1-Q1 stands: no; our default in {INTENT}-r2-Q1, which he left alone, differs: yes, small", out)
        self.assertEqual(set(self.criteria()), {"r1-C1"})
        self.assertIn("question_not_decided", self.command("criterion", f"{INTENT}-r2-Q1", "--statement", "The hours are on the door", "--check", "look", fails=True))
        self.assertIn("applied", self.command("criterion", f"{INTENT}-r1-Q1", "--statement", "The door is bare", "--check", "look"))
        kept = {name: value for name, value in self.rows("r2-Q1")[0].items() if name not in ("intent", "to", "class", "again_of", "answered_by_request", "answered_at", "adds")}
        with self.assertRaises(MODULE.Refused) as refused:
            self.apply("settle_question_again", **kept, question=self.ref("question", f"{INTENT}-r2-Q1"), intent=self.ref("intent", INTENT), again_of=self.ref("question", f"{INTENT}-r1-Q1"),
                       answered_by_request=self.ref("request", self.first))
        self.assertIn("his_decision_stands", str(refused.exception))
        # What he presses later does replace it; taking that back does not make our default the state of the matter.
        self.settle(again, pasted(again, ("Q1", "(1) yes, small")))
        self.assertEqual([row["state"] for row in self.rows("r1-Q1", "r2-Q1")], ["replaced", "answered"])
        for written in (1, 0):
            self.assertIn(f"{written} written", self.settle(again, pasted(again)))
            row, = self.rows("r2-Q1")
            self.assertEqual((row["state"], row["differs"]), ("open", f"{MODULE.TAKEN_BACK}no"))
        self.assertIn("r2-Q1", self.open())

    # spec: specs/ap/interview.md#R35
    def test_an_answer_outside_our_options_is_his_own_words_once_they_are_read_so(self):
        text = pasted(tea_round(), ("Q1", NONE, "only on Sundays"), ("Q2", "안 누름, 추천은 (1,3) green / barley", "only coffee"), ("Q3", "아직 안 정함", "my aunt pours"), ("P1", NONE, "cups yes, a shelf no"),
                      ("C1", NONE, "two guests, not one"))
        err = self.settle(tea_round(), text, {"Q1": "same: as he chose"}, fails=True)
        self.assertIn("reading_impossible@Q1", err)
        self.assertIn("reading_missing@P1: → none of these (pressed: yes); his words: cups yes, a shelf no", err)
        self.settle(tea_round(), text, {key: "own: trial" for key in ("Q1", "Q2", "Q3", "P1", "C1")})
        rows = self.rows()
        self.assertEqual({key: (row["state"], row["answer"], row.get("choice"), row["pressed"]) for key, row in rows.items() if row.get("reason")},
                         {"r1-Q1": ("answered", "only on Sundays", None, "yes"), "r1-Q2": ("answered", "only coffee", None, "typed"), "r1-Q3": ("answered", "my aunt pours", None, "typed"),
                          "r1-P1": ("answered", "cups yes, a shelf no", None, "yes"), "r1-C1": ("answered", "two guests, not one", None, "yes")})
        self.assertEqual((rows["r1-Q1"]["options"], rows["r1-Q1"]["default_answer"], rows["r1-Q1"]["reading"]), (["yes, one line", "no"], "yes, one line", "trial"))
        self.assertEqual((self.open(), set(self.criteria())), (set(), {"r1-C2"}))
        self.assertIn("none of the options was taken; his own words: only on Sundays", self.command("thread", f"{INTENT}-r1-Q1"))
        # A tick that says otherwise is his, or on an old page may be his: then his words decide nothing.
        for tick, old in (("(2) no", False), ("(1) yes, one line", True)):
            ticked = pasted(tea_round(), ("Q1", tick, "only on Sundays"), old=old)
            self.assertIn("reading_impossible@Q1", self.settle(tea_round(), ticked, {"Q1": "own: on Sundays"}, fails=True))
            self.settle(tea_round(), ticked, {"Q1": "differs: he says Sundays"})
            self.assertEqual((self.rows("r1-Q1")[0]["state"], self.rows("r1-Q1")[0].get("answer")), ("open", None))
        self.settle(tea_round(), "only on Sundays", {"Q1": {"reading": "own: on Sundays alone"}}, self.request("only on Sundays"), page=False)  # asked again, he types
        row, = self.rows("r1-Q1")
        self.assertEqual((row["state"], row["answer"], row.get("choice"), row["pressed"], row.get("differs")), ("answered", "only on Sundays", None, "typed", None))
        # Nothing ticked out of several is a choice and no words; none of these without words is no answer.
        self.settle(tea_round(), pasted(tea_round(), ("Q1", NONE), ("Q2", "() 없음")))
        self.assertEqual([(row["state"], row.get("answer"), row["pressed"]) for row in self.rows("r1-Q1", "r1-Q2")], [("open", None, "yes"), ("answered", None, "yes")])

    # spec: specs/ap/interview.md#R32
    def test_a_short_word_gives_the_choice_and_no_reason(self):
        word = self.request("a. 2 as recommended. 4 The Kettle, because it sings")
        named = {"Q1": {"choice": "(1)", "words": "a.", "reading": "picks: our option a, one line"}, "Q2": {"choice": "추천", "words": "2 as recommended.", "reading": "picks: green and barley"},
                 "Q4": {"choice": '= "The Kettle"', "words": "4 The Kettle, because it sings", "reading": "same: the name"}}
        self.settle(tea_round(), "typed", named, word, page=False)
        self.assertEqual([(row["state"], row["choice"], row.get("reason"), row["reading"]) for row in self.rows("r1-Q1", "r1-Q2", "r1-Q4")],
                         [("answered", ["yes, one line"], None, "our option a, one line"), ("answered", ["green", "barley"], None, "green and barley"), ("answered", ["The Kettle"], "4 The Kettle, because it sings", "the name")])
        self.assertIn("he gave no reason", self.command("thread", f"{INTENT}-r1-Q1"))
        self.assertIn("words_not_his@Q1", self.settle(tea_round(), "typed", {"Q1": {**named["Q1"], "words": "b."}}, word, page=False, fails=True))
        self.assertIn("reading_impossible@Q1", self.settle(tea_round(), "typed", {"Q1": {"words": "a.", "reading": "picks: a"}}, word, page=False, fails=True))
        self.assertIn("reading_impossible@Q1", self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line", "small")), {"Q1": "picks: a"}, fails=True))  # a note beside a tick is never dropped

    # spec: specs/ap/interview.md#R25
    def test_the_time_of_an_answer_is_that_of_his_message(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")))
        first = self.rows("r1-Q1")[0]["answered_at"]
        later = self.request("another answer")
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(1) yes, one line")), None, later)
        q1, q2 = self.rows("r1-Q1", "r1-Q2")
        self.assertEqual((q1["answered_at"], q2["answered_at"]), (self.store.one("request", later)["fields"]["said_at"], first))
        self.assertLess(first, q1["answered_at"])

    EXPECT = ("--counted", "guests who ask for the hours", "--until-now", "9 of 20 guests", "--from", "2026-06-02", "--until", "2026-06-30", "--least", "15", "--right-if", "fewer than 3 of 20 ask")

    # spec: specs/ap/interview.md#R38
    def test_what_is_expected_of_an_answer_is_made_from_its_parts_and_stands_beside_it(self):
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no", "a secret of mine"), ("C2", "맞음"), tail=["[꼭 답할 것 중 남음] Q3", "[화면에서 보지 않음] Q4"]), {"Q1": "same: bare"})
        self.assertIn("Nothing is expected yet of (interview expect):\n- r1-Q1", out)
        q1 = f"{INTENT}-r1-Q1"
        self.assertIn("nothing is expected of this answer", self.command("thread", q1))
        for at in range(0, len(self.EXPECT), 2):
            self.assertIn(f"part_missing@{self.EXPECT[at]}", self.command("expect", q1, *self.EXPECT[:at], *self.EXPECT[at + 2:], fails=True))
        for option, value, code in (("--until", "2026-06-01", "end_before_start"), ("--least", "0", "least_below_one"), ("--least", "some", "least_below_one"), ("--from", "soon", "day_malformed"), ("--counted", "가" * 300, "too_long")):
            words = list(self.EXPECT)
            words[words.index(option) + 1] = value
            self.assertIn(code, self.command("expect", q1, *words, fails=True))
        for item in ("Q3", "Q4"):
            self.assertIn("question_not_decided", self.command("expect", f"{INTENT}-r1-{item}", *self.EXPECT, fails=True))
        before = self.changes()
        self.command("expect", q1, *self.EXPECT)
        self.command("expect", q1, *self.EXPECT)
        self.assertEqual(self.changes(), before + 1)
        (key, row), = self.store.search("decision", {"eq": ["kind", "owner_choice"]}).items()
        fields = {name: MODULE.plain(value) for name, value in row["fields"].items()}
        self.assertEqual((fields["question"], fields["due_at"], fields["intent"]), (q1, "2026-06-30T23:59:59Z", INTENT))
        self.assertEqual(fields["expected"], "Counted: guests who ask for the hours. Until now: 9 of 20 guests. From 2026-06-02 until 2026-06-30. Fewer than 15 cases looked at: not known. Right if: fewer than 3 of 20 ask. Otherwise it was wrong.")
        self.assertIn("N counts the cases looked at, not the faults found", " ".join(subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "expect"], capture_output=True, text=True, timeout=60).stderr.split()))
        self.assertFalse([name for name in fields if "secret" in str(fields[name]) or "opening hours" in str(fields[name])])  # these properties are not restricted
        self.assertNotIn("r1-Q1", self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no", "a secret of mine")), {"Q1": "same: bare"}).partition("Nothing is expected")[2])
        self.assertIn(key, [r["subject"] for r in json.loads(subprocess.run([ONT, "--sql-store", str(self.place), "fn", "sql_decisions_due"], capture_output=True, text=True, env={**ENV, "ONT_ROLE": "lead"}, timeout=60).stdout)["answer"]])
        self.assertIn("  outcome: not judged yet", self.command("thread", q1))
        self.apply("judge_decision", decision=row["id"], outcome="failed", note="7 of 20 asked")
        thread = self.command("thread", q1)
        for line in ("seen: 왜 묻나: why Q1", "options: yes, one line / no", "choice: no", "reason: a secret of mine", "answered at 2026-06-01T10:", f"expected, {key}:", "  Counted: guests who ask", "no criterion rests on this answer"):
            self.assertIn(line, thread)
        self.assertRegex(thread, r"  outcome: failed, 20\S+Z: 7 of 20 asked")
        for question_, code in ((f"{INTENT}-r1-Q3", "question_not_decided"), (f"{INTENT}-r9-Q9", "question_not_decided")):
            with self.assertRaises(MODULE.Refused) as refused:
                self.apply("record_decision", decision=self.ref("decision", "by-hand"), question=self.ref("question", question_), intent=self.ref("intent", INTENT), kind="owner_choice", statement="s", reason="r", basis="b", session="t")
            self.assertIn(code, str(refused.exception))

    # spec: specs/ap/interview.md#R37
    def test_what_a_message_did_not_show_him_stands_apart_from_what_he_saw(self):
        round_ = tea_round()
        for index, parts in ((0, {"because": None, "against": None, "now": None}), (1, {"because": "it is cheap", "against": "none found in two books of tea", "now": [0, 2]}), (3, {"against": None, "now": "none"})):
            round_["questions"][index].update(parts)
        message = "1 no, 2 as recommended, 4 as recommended"
        word = self.request(message)
        given = {"Q1": {"choice": "(2)", "words": "1 no", "reading": "picks: no"}, "Q2": {"choice": "추천", "words": "2 as recommended", "reading": "picks: green, barley"},
                 "Q4": {"choice": "추천", "words": "4 as recommended", "reading": "picks: Tea Room"}}
        self.assertIn("not_shown_on_a_page@questions/Q1: because, against, now", self.settle(round_, message, given, word, fails=True))
        self.assertEqual(self.rows(), {})
        self.settle(round_, message, given, word, page=False)
        seen = {key: row["seen"] for key, row in self.rows().items()}
        self.assertIn("보여 드리지 않은 것: 추천하는 까닭, 반대되는 점, 지금까지의 방식", seen["r1-Q1"])
        self.assertFalse([line for line in seen["r1-Q1"] if line.startswith(("추천", "지금까지는"))])
        self.assertIn("추천에 반대되는 점: 이 안에 반대되는 점을 아무도 찾지 못했습니다 (찾아본 곳: two books of tea)", seen["r1-Q2"])  # somebody looked: that is another thing
        self.assertFalse([line for line in seen["r1-Q2"] if "보여 드리지 않은" in line])
        self.assertIn("보여 드리지 않은 것: 반대되는 점", seen["r1-Q4"])
        out = self.command("thread", f"{INTENT}-r1-Q1").splitlines()
        self.assertIn("not shown to him: 추천하는 까닭, 반대되는 점, 지금까지의 방식", out)
        self.assertFalse([line for line in out if line.startswith("seen:") and "보여 드리지 않은" in line])
        self.assertNotIn("not shown to him", self.command("thread", f"{INTENT}-r1-Q2"))

    def record(self, *told, session="0a1b2c3d-invented", model="claude-invented-9"):
        """An invented record of a session: what the model said, and when."""
        place = self.dir / "config/projects/a-place"
        place.mkdir(parents=True, exist_ok=True)
        lines = [{"type": "user", "after": "assistant", "timestamp": "2026-06-01T09:00:00.000Z", "message": {"content": [{"type": "text", "text": text}]}} for _, text in told]  # a tool that printed it told him nothing
        lines += [{"type": "assistant", "timestamp": at, "message": {"model": model, "content": [{"type": "thinking", "thinking": "..."}, {"type": "text", "text": text}]}} for at, text in told]
        (place / f"{session}.jsonl").write_text("\n".join(json.dumps(line) for line in lines), encoding="utf-8")
        return {"CLAUDE_CONFIG_DIR": str(self.dir / "config")}

    # spec: specs/ap/interview.md#R39
    def test_the_program_says_whether_what_he_was_shown_is_copied_or_retold(self):
        retold, copied = "shown: retold by the one who wrote the round", "shown: copied"
        round_ = {**tea_round(), "proposals": [], "criteria": [], "questions": [
            {**question("Q1", "Hours on the door?", ["yes, one line", "no"], 0), "shows": ["a guest sees it", "the door stays bare"], "because": "it saves a call", "against": None, "now": 1, "by": "claude-x-1, session 1b2c3d4e"},
            question("Q2", "Who pours?", ["we", "the guest"], 1)]}
        message = "**Hours on the door?** why Q1\n  a. yes, one line (it saves\n a call): a guest sees it\n  b. `no`: the door stays bare\n\nWho pours? why Q2\n a. we b. the guest"
        shown, given, word = self.dir / "message.md", {"Q1": {"choice": "(2)", "words": "1-b", "reading": "picks: no"}}, self.request("1-b")
        said_at, later = "2026-06-01T10:01:59.999Z", "2026-06-01T10:59:00.000Z"

        def row():
            return self.rows("r1-Q1")[0]["given"]

        def settled(*options, **more):
            return self.settle(round_, "1-b", given, word, *options, page=False, **more).splitlines()
        self.assertEqual((retold in settled(), row()[-1]), (True, retold))
        for gone, place in (("the door stays bare", "Q1 (shows)"), ("it saves\n a call", "Q1 (because)"), ("Who pours?", "Q2 (ask)"), ("the guest", "Q2 (options, default)")):
            shown.write_text(message.replace(gone, "something else"), encoding="utf-8")
            self.assertIn(f"{retold}; not in {shown.resolve()} word for word: {place}", settled("--shown", shown))
            self.assertEqual(row()[-1], retold)
        # A file that holds every text proves only that somebody wrote it; so does the record when he was told after he had answered.
        shown.write_text(message, encoding="utf-8")
        for told in ((), ((later, message),), ((said_at, message.replace("no", "never")),)):
            env = self.record(*told) if told else {}
            self.assertIn(f"{retold}; {shown.resolve()} holds every text, but no message in the record of the session (0a1b2c3d, 1b2c3d4e) does", settled("--shown", shown, env=env))
            self.assertEqual(row()[-1], retold)
        for name in ("r.json", "again.json"):
            (self.dir / "again.json").write_bytes((self.dir / "r.json").read_bytes())
            self.assertIn("shown_is_the_round@--shown", self.settle(round_, "1-b", given, word, "--shown", self.dir / name, page=False, fails=True))
        # Told by the session that proposed it, not by the one that settles it.
        self.assertIn(copied, settled("--shown", shown, env=self.record((said_at, "Before it: " + message), session="1b2c3d4e-invented")))
        self.assertEqual((row()[-1], row()[0].split(" ")[0]), (copied, str(shown.resolve())))
        self.assertIn("보여 드리지 않은 것: 반대되는 점", self.rows("r1-Q1")[0]["seen"])
        thread = self.command("thread", f"{INTENT}-r1-Q1").splitlines()
        self.assertEqual([line for line in thread if line.startswith(("shown:", "not shown"))], ["not shown to him: 반대되는 점", copied])
        self.assertFalse([line for line in thread if line.startswith("given:") and copied in line])
        self.assertIn("0 written", settled()[0])  # said without the record, it stays as it was proved
        self.assertEqual(row()[-1], copied)
        self.assertIn("shown_beside_a_page@--shown", self.settle(round_, "1-b", given, word, "--shown", shown, fails=True))

    # spec: specs/ap/interview.md#R39
    def test_a_page_proves_what_it_holds_and_not_by_its_digest(self):
        paged = tea_round(2)
        self.assertIn("shown: copied", self.settle(paged, pasted(paged, ("Q1", "(2) no"))).splitlines())
        bare = {**tea_round(3), "questions": [question("Q1", 'The "sign" <b> of the door?', ["yes", "no"], 0)], "proposals": [], "criteria": []}
        self.assertIn("shown: copied", self.settle(bare, pasted(bare, ("Q1", "(2) no"))).splitlines())
        digest = self.dir / "digest.html"
        digest.write_text(f"{MODULE.digest_of(bare)} yes", encoding="utf-8")
        out = self.settle(bare, pasted(bare, ("Q1", "(2) no")), None, None, "--page", digest)
        self.assertIn(f"shown: retold by the one who wrote the round; not in {digest.resolve()} word for word: Q1 (ask, why, options)", out.splitlines())
        self.assertEqual(self.rows("r3-Q1")[0]["given"][-1], "shown: retold by the one who wrote the round")

    # spec: specs/ap/interview.md#R38
    def test_an_expectation_belongs_to_the_answer_it_was_made_for(self):
        round_, q1, title = {**tea_round(), "proposals": [], "criteria": []}, f"{INTENT}-r1-Q1", "Expected of an earlier answer"
        self.settle(round_, pasted(round_, ("Q1", "(1) yes, one line")))
        self.command("expect", q1, *self.EXPECT)
        first, = self.store.search("decision", {"eq": ["kind", "owner_choice"]})
        self.assertNotIn("earlier answer", self.command("thread", q1))
        # The same answer with words beside it is the same answer.
        out = self.settle(round_, pasted(round_, ("Q1", "(1) yes, one line", "gladly")), {"Q1": "same: as he chose"})
        self.assertIn("1 written", out)
        self.assertNotIn(title, out)
        self.assertNotIn("earlier answer", self.command("thread", q1))
        out = self.settle(round_, pasted(round_, ("Q1", "(2) no")))
        self.assertIn(f"{title}: judge it unclear, and say anew what is expected:\n- {first} ({q1}): Counted: guests who ask", out)
        self.assertRegex(out, r"Nothing is expected yet of \(interview expect\):\n- r1-Q1")
        thread = self.command("thread", q1)
        self.assertIn(f"expected, {first}:\n  made for an earlier answer: another one stands now\n  Counted:", thread)
        self.assertIn("nothing is expected of this answer yet", thread)
        # The same parts can be expected of the answer that stands, and only that one is its own.
        self.assertIn("applied", self.command("expect", q1, *self.EXPECT))
        second, = set(self.store.search("decision", {"eq": ["kind", "owner_choice"]})) - {first}
        thread = self.command("thread", q1)
        self.assertEqual((thread.count("made for an earlier answer"), "nothing is expected of this answer yet" in thread), (1, False))
        self.apply("judge_decision", decision=self.ref("decision", first), outcome="unclear", note="he chose otherwise")
        out = self.settle(round_, pasted(round_, ("Q1", "(2) no", "but yes on feast days")), {"Q1": "differs: no, and yes"})
        self.assertIn(f"- {second} ({q1}): ", out)
        self.assertNotIn(first, out)
        self.assertIn("  made for an earlier answer: the item is open again\n", self.command("thread", q1))
        self.settle(round_, pasted(round_, ("Q1", "(2) no")))
        again = {**tea_round(2), "proposals": [], "criteria": [], "questions": [question("Q1", "Hours on the door after all?", ["yes", "no"], 0, again_of="r1-Q1")]}
        out = self.settle(again, pasted(again, ("Q1", "(1) yes")))
        self.assertIn(f"- {second} ({q1}): ", out)
        self.assertIn("  made for an earlier answer: the item was asked again\n", self.command("thread", q1))

    # spec: specs/ap/interview.md#R38
    def test_a_choice_of_his_is_no_decision_by_hand(self):
        parts = dict(decision=self.ref("decision", "by-hand"), intent=self.ref("intent", INTENT), statement="He chose (a).", reason="r", basis="b", session="t", expected="It works.", due_at="2026-07-01T00:00:00Z")
        with self.assertRaises(MODULE.Refused) as refused:
            self.apply("record_decision", kind="owner_choice", **parts)
        self.assertIn("owner_choice_without_question", str(refused.exception))
        self.apply("record_decision", kind="approval_with_reason", **parts)

    # spec: specs/ap/interview.md#R37
    def test_a_question_he_answered_first_keeps_only_what_he_saw(self):
        leans = {"because": "it is less work", "against": "a guest may spill"}
        round_ = {**tea_round(), "proposals": [], "criteria": [], "questions": [question(key, f"Who pours {key}?", ["we", "the guest"], 1, first=True, **leans) for key in ("Q1", "Q2", "Q3")]}
        shown, hidden = ["추천하는 까닭: it is less work", "추천에 반대되는 점: a guest may spill", "추천: 답한 뒤에 보임"], ["보여 드리지 않은 것: 추천, 추천하는 까닭, 반대되는 점"]

        def seen():
            return [row["seen"][1:] for row in self.rows("r1-Q1", "r1-Q2", "r1-Q3")]
        self.settle(round_, pasted(round_, ("Q1", "(1) we"), ("Q2", NONE, "my aunt")), {"Q2": "own: the aunt"})
        self.assertEqual(seen(), [shown, hidden, hidden])
        # Once he presses, the page shows it; what he has seen stays seen when he takes his tick back.
        self.settle(round_, pasted(round_, ("Q1", NONE, "my aunt"), ("Q2", "(2) the guest")), {"Q1": "own: the aunt"})
        self.assertEqual(seen(), [shown, shown, hidden])

    # spec: specs/ap/interview.md#R40
    def test_settle_names_what_the_round_file_leaves_out(self):
        round_ = {**tea_round(), "proposals": [], "criteria": []}
        round_["questions"][0].update(because="b", against="", now=1, by="claude-x-1, session 1b2c3d4e")
        round_["questions"][1].update(against=None, now=[0, 2])
        out = self.settle(round_, "1-b", {"Q1": {"choice": "(2)", "words": "1-b", "reading": "picks: no"}}, self.request("1-b"), page=False)
        self.assertIn("Left out of the round file, so no row says it (interview check and message ask for it):\n- against: Q1, Q3, Q4\n- now: Q3, Q4\n- by: Q2, Q3, Q4\n", out)
        self.assertFalse([line for line in self.rows("r1-Q1")[0]["seen"] if "반대" in line])  # an empty one is no finding of anybody

    # spec: specs/ap/interview.md#R37
    def test_a_row_holds_who_proposed_and_who_answered(self):
        round_ = {**tea_round(), "proposals": [], "criteria": [], "people": {"owner": "the owner of the room"}}
        for item, by in zip(round_["questions"], ("claude-x-1, session 1b2c3d4e", "the owner of the room (owner)", "somebody else")):
            item["by"] = by
        self.settle(round_, pasted(round_, ("Q1", "(2) no")))
        self.assertEqual([(row["from"], row["said_by"]) for row in self.rows("r1-Q1", "r1-Q2", "r1-Q3", "r1-Q4")],
                         [("claude-x-1, session 1b2c3d4e", "owner"), ("owner", "owner"), ("interview", "owner"), ("interview", "owner")])
        self.assertIn("proposed by claude-x-1, session 1b2c3d4e", self.command("thread", f"{INTENT}-r1-Q1"))
        second, old = tea_round(2), tea_round(3)
        self.settle(second, pasted(second, ("Q1", "(2) no")), beside={"Q2": {"asked": "sister"}})
        self.assertEqual([row["said_by"] for row in self.rows("r2-Q1", "r2-Q2")], ["user", "not known"])
        self.settle(old, pasted(old, ("Q1", "(2) no"), old=True))  # a page that did not keep the press did not ask who answers
        self.assertEqual(self.rows("r3-Q1")[0]["said_by"], "not known")

    # spec: specs/ap/interview.md#R25
    def test_the_queue_names_the_way_that_is_open_for_an_item_of_a_round(self):
        round_ = {**tea_round(), "proposals": [], "criteria": []}
        self.settle(round_, pasted(round_, ("Q1", "(2) no")))
        self.apply("ask_question", question=self.ref("question", "by-hand"), intent=self.ref("intent", INTENT), to="user", text="Shall we?", **{"from": "the Lead", "class": "decision"})
        due = json.loads(subprocess.run([ONT, "--sql-store", str(self.place), "fn", "sql_decisions_due"], capture_output=True, text=True, env={**ENV, "ONT_ROLE": "lead"}, timeout=60).stdout)["answer"]
        self.assertEqual({row["subject"]: row["recommended_action"] for row in due if row["kind"] == "question_due"}, {f"{INTENT}-r1-Q3": "action:settle_question", "by-hand": "action:answer_question"})

    # spec: specs/ap/interview.md#R24
    def test_the_thread_shows_what_he_typed_from_his_own_message(self):
        picks = {"Q1": {"choice": "(2)", "words": "1-b.", "reading": "picks: no"}}
        short = self.request("1-b.\n2-a.")
        self.settle(tea_round(), "1-b.\n2-a.", picks, short, page=False)
        before = self.changes()
        out = self.command("thread", f"{INTENT}-r1-Q1").splitlines()
        self.assertIn(f"he typed, whole, in {short}: 1-b. ⏎ 2-a.", out)
        self.assertIn("he gave no reason", out)
        self.assertEqual(self.changes(), before)
        message = "2-b. " + "가" * 200 + " the end"
        long = self.request(message)
        self.settle(tea_round(), message, {"Q2": {"choice": "(2)", "words": "2-b.", "reading": "picks: black"}}, long, page=False)
        line, = [line for line in self.command("thread", f"{INTENT}-r1-Q2").splitlines() if line.startswith("he typed")]
        head, _, words = line.partition(": ")
        self.assertEqual(head, f"he typed {len(message.encode())} bytes in {long}; which part answers this was not kept, here are the first 300")
        self.assertTrue(message.startswith(words.removesuffix("…")) and 290 <= len(words.encode()) <= 300, words)
        # Where his words are the reason or stand on the page, they are shown already.
        self.settle(tea_round(), "1-b. I like it bare", {"Q1": {**picks["Q1"], "words": "I like it bare", "reading": "same: bare"}}, self.request("1-b. I like it bare"), page=False)
        self.assertNotIn("he typed", self.command("thread", f"{INTENT}-r1-Q1"))
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")))
        self.assertNotIn("he typed", self.command("thread", f"{INTENT}-r1-Q1"))

    # What is expected of an answer and what came of it stand on the criterion that rests on it (DESIGN-B-5).
    # spec: specs/ap/interview.md#R24
    def test_the_thread_says_what_came_of_an_answer_or_that_nothing_rests_on_it(self):
        round_ = tea_round()
        round_["questions"][0]["against"] = "None found in the book of guests"
        self.settle(round_, pasted(MODULE.spoken(round_), ("Q1", "(2) no"), ("C1", "맞음"), ("C2", "맞음")))
        out = self.command("thread", f"{INTENT}-r1-Q1")
        self.assertRegex(out, r"seen: .*추천에 반대되는 점: 이 안에 반대되는 점을 아무도 찾지 못했습니다 \(찾아본 곳: the book of guests\)")
        self.assertIn("no criterion rests on this answer", out)
        found = {key: row["id"] for key, row in self.criteria().items()}
        self.assertIn("  result: not checked yet", self.command("thread", f"{INTENT}-r1-C1"))
        self.apply("check_criterion", criterion=found["r1-C1"], state="fail", evidence="she called us twice")
        word = self.ref("request", self.request("let it go"))
        self.apply("route_request", request=word, subject=self.ref("intent", INTENT))
        self.apply("waive_criterion", criterion=found["r1-C2"], by=word, reason="cups do chip")
        out = self.command("thread", f"{INTENT}-r1-C1")
        self.assertRegex(out, r"  result: fail, checked 20\S+Z: she called us twice\n")
        self.assertNotIn("no criterion rests on this answer", out)
        self.assertRegex(self.command("thread", f"{INTENT}-r1-C2"), r"  result: waived by \S+: cups do chip\n")

    # spec: specs/ap/interview.md#R19
    # spec: specs/ap/interview.md#R35
    def test_two_people_who_each_answer_in_their_own_words_are_not_taken_to_agree(self):
        round_ = {**tea_round(), "people": {"me": "I", "sister": "my sister"}, "questions": [question("Q1", "Hours on the door?", ["yes", "no"], 0)], "proposals": [], "criteria": []}
        for who, words in (("me", "on Sundays"), ("sister", "on Mondays")):
            self.settle(round_, pasted(round_, ("Q1", NONE, words), who=who), {"Q1": "own: a day"})
        mine, hers = self.rows("r1-Q1-me", "r1-Q1-sister")
        self.assertEqual((mine["state"], hers["state"], hers["differs"]), ("answered", "open", "two people answered unlike: me: on Sundays; sister: on Mondays"))
        self.settle(round_, pasted(round_, ("Q1", NONE, "on Mondays"), who="me"), {"Q1": "own: a day"})
        self.assertEqual([(row["state"], row["answer"]) for row in self.rows("r1-Q1-me", "r1-Q1-sister")], [("answered", "on Mondays")] * 2)

    # spec: specs/ap/interview.md#R9
    # spec: specs/ap/interview.md#R27
    def test_a_choice_that_a_reader_took_from_his_words_does_not_say_that_he_pressed_it(self):
        word = self.request("1 no, the rest as recommended")
        named = {"Q1": {"choice": "(2)", "words": "1 no", "reading": "same: no hours"}, **{key: {"choice": "추천", "words": "the rest as recommended", "reading": "same: as recommended"} for key in ("Q2", "Q4")}}
        self.settle(tea_round(), "1 no, the rest as recommended", named, word, page=False)
        self.assertEqual([(row["pressed"], row["choice"], row["default_answer"]) for row in self.rows("r1-Q1", "r1-Q2", "r1-Q4")],
                         [("typed", ["no"], "yes, one line"), ("typed", ["green", "barley"], "green / barley"), ("typed", ["Tea Room"], "Tea Room")])
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")))
        self.assertEqual(self.rows("r1-Q1")[0]["pressed"], "yes")
        item = {"intent": self.ref("intent", INTENT), "from": "interview", "text": "Who pours?", "round": 1, "item_kind": "question", "asked_at": "2026-06-01T10:00:00Z", "answered_by_request": self.ref("request", word)}
        with self.assertRaises(MODULE.Refused) as refused:
            self.apply("settle_question", question=self.ref("question", f"{INTENT}-r1-Q9"), pressed="typed", choice=["we"], **item, state="answered", reason="we do")
        self.assertIn("typed_without_a_reading", str(refused.exception))

    # spec: specs/ap/interview.md#R36
    def test_an_old_round_is_told_beside_its_file_who_was_asked_and_what_it_asked_again(self):
        first, second = tea_round(), tea_round(2)
        self.settle(first, pasted(first, ("Q1", "(2) no"), ("Q3", "아직 안 정함", "later"), old=True), {"Q3": "differs: not yet"})
        text, word = pasted(second, ("Q3", "(1) we"), old=True), self.request("a pasted answer")
        self.settle(second, text, None, word)
        before = self.rows()
        self.assertIn("r1-Q3", self.open())
        beside = {"Q3": {"again_of": "r1-Q3", "asked": "sister"}, "Q1": {"asked": ["me", "sister"], "again_of": "r1-Q1"}}
        self.assertIn("2 written", self.settle(second, text, None, word, beside=beside))
        rows = self.rows()
        self.assertEqual({key for key in rows if rows[key] != before[key]}, {"r1-Q3", "r2-Q1", "r2-Q3"})
        self.assertEqual((rows["r1-Q3"]["state"], rows["r2-Q3"]["asked"], rows["r2-Q3"]["again_of"], rows["r2-Q1"]["asked"], rows["r2-Q1"]["said_by"]), ("replaced", "sister", f"{INTENT}-r1-Q3", "me, sister", "not known"))
        self.assertNotIn("r1-Q3", self.open())
        for again in (None, beside):  # said once, it stays, and the page he answered is still the same
            self.assertIn("0 written", self.settle(second, text, None, word, beside=again))
        self.assertEqual(self.rows(), rows)
        self.settle(second, pasted(second, ("Q3", "(2) the guest"), ("Q1", "(2) no"), old=True))  # a correction that says nothing of it
        self.assertEqual([(row["choice"], row["asked"], row["again_of"]) for row in self.rows("r2-Q3", "r2-Q1")], [(["the guest"], "sister", f"{INTENT}-r1-Q3"), (["no"], "me, sister", f"{INTENT}-r1-Q1")])
        self.assertEqual((rows["r1-Q1"]["state"], self.rows("r1-Q1")[0]["state"]), ("answered", "replaced"))  # closed by his press, not by our default
        word = self.request("a pasted answer")
        for code, wrong in (("beside_unknown@Q9", {"Q9": {"asked": "me"}}), ("beside_malformed@Q1", {"Q1": {"ask": "me"}}), ("beside_malformed@Q1", {"Q1": {"asked": "My Sister"}}), ("beside_malformed@Q1", {"Q1": {"again_of": "r2-Q3"}})):
            self.assertIn(code, self.settle(second, text, None, word, beside=wrong, fails=True))
        told = {**tea_round(3), "people": {"me": "I"}}
        told["questions"][0]["again_of"] = "r2-Q1"
        err = self.settle(told, pasted(told), beside={"Q1": {"again_of": "r1-Q1", "asked": "me"}}, fails=True)
        self.assertIn("beside_known@Q1: again_of", err)
        self.assertIn("beside_known@Q1: asked", err)

    # spec: specs/ap/interview.md#R11
    # spec: specs/ap/interview.md#R20
    def test_what_is_not_carried_of_the_round_and_a_line_of_the_page_alone_are_named(self):
        round_ = {**tea_round(), "stage": "design", "decided": ["we paint the door"]}
        text = pasted(round_, whole="make it warm", tail=["[꼭 답할 것 중 남음] Q3", "#warm colours please", "#look none · saw marble", "  덧붙임: bolder"])
        out = self.settle(round_, text, {"all": "same: bolder"}, page="return '\\n#look ' + pick; \"#warmth\"")
        self.assertEqual(self.rows("r1-all")[0]["reason"], "make it warm #warm colours please bolder")
        self.assertIn("Not carried:\n- of the round itself, kept in its file alone: decided, stage\n- a line of the page, no words of his: #look none · saw marble", out)
        out = self.settle(tea_round(2), pasted(tea_round(2)))
        self.assertIn("kept in its file alone: title", out)

    # spec: specs/ap/interview.md#R6
    def test_what_check_lets_through_is_never_too_long_for_settle(self):
        for number, size in enumerate((100, 3900, 4100), 1):
            round_ = {**tea_round(number), "questions": [question("Q1", "Which?", ["a", "b"], 0, shows=["s" * size, "t" * size], because="b" * size)]}
            checked = MODULE.length_faults(round_, "r.json")
            settled = self.settle(round_, pasted(round_), fails=size == 4100)
            self.assertEqual(bool(checked), size == 4100, checked)
            if checked:
                self.assertIn(checked[0], settled)


if __name__ == "__main__":
    unittest.main()
