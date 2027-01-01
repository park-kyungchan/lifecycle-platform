"""Tests of the way of an interview round into the store: `interview settle`, `criterion` and `thread` of
content/skills/interview/scripts/interview, on a scratch directory store with ontology/work.schema.json as it is.
Everybody and everything in the rounds is invented: two people who open a tea room.
They need an `ont` (ONT_BIN, else on PATH) and uid 0, which alone it admits; elsewhere they are a declared skip (ci/skips.json).
Run: python3 -I -B -m unittest discover -s ci -p 'test_interview_settle.py'
"""
import importlib.machinery
import importlib.util
import json
import os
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
ENV = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE", "ONT_BIN")}
INTENT = "tea-room"
SCRATCH = None
WHOLE = {"id": INTENT, "title": "The tea room"}


def setUpModule():
    global SCRATCH
    if not ONT or os.geteuid() != 0:
        with open(os.environ.get("CHECK_SKIPS") or os.devnull, "a", encoding="utf-8") as skips: skips.write("interview-settle-store\n")
        raise unittest.SkipTest("no ont that admits this user")
    SCRATCH = Path(tempfile.mkdtemp(prefix="interview-settle."))
    empty = SCRATCH / "empty"
    empty.mkdir(mode=0o700)
    (empty / "roles.json").write_text(json.dumps({"principals": {"uid:0": ["lead"]}}), encoding="utf-8")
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


def insert_head(path, object_type, key, fields):
    wrapped = json.dumps({name: {"kind": "value", "value": value} for name, value in fields.items()})
    version = json.loads(SCHEMA.read_text(encoding="utf-8"))["version"]
    with sqlite3.connect(path) as db:
        row = db.execute("INSERT INTO history(type, key, revision, source_revision, observed_at, fresh_until, change, coverage, fields, lineage, ingested_at, schema_version) "
                         "VALUES (?, ?, 'r1', 'r1', 1, 253402300799, 'initial', 'complete', ?, ?, 1, ?)",
                         (object_type, key, wrapped, json.dumps({"artifact_sha256": "0" * 64, "pointer": "/edits/0"}), version))
        db.execute("INSERT INTO heads(type, key, fields, revision, sequence, scope, retracted) VALUES (?, ?, ?, 'r1', ?, ?, 0)",
                   (object_type, key, wrapped, row.lastrowid, json.dumps({"namespace": {"account": "root", "instance": "vps://palantirkc"}, "domain": "work", "keys": {}})))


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

    def settle(self, round_, text, readings=None, request=None, *options, env=None, fails=False):
        """Through the command, as the Lead runs it. Answers what it printed."""
        (self.dir / "r.json").write_text(json.dumps(round_), encoding="utf-8")
        (self.dir / "a.txt").write_text(text, encoding="utf-8")
        (self.dir / "f.json").write_text(json.dumps(readings or {}), encoding="utf-8")
        request = request or self.request("a pasted answer")
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "settle", self.dir / "r.json", self.dir / "a.txt", "--readings", self.dir / "f.json",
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
        return {MODULE.plain(row["fields"].get("question")).removeprefix(INTENT + "-"): row for row in self.store.search("criterion", {"in": ["state", ["open", "pass", "fail"]]}).values()}

    def changes(self):
        """How many actions the store has applied."""
        with sqlite3.connect(self.place / "work.sqlite") as db:
            return db.execute("select count(*) from action_log").fetchone()[0]

    # Decisions 1, 2 and 3: what is kept of an item, and its state.
    def test_each_item_is_one_question_with_all_that_he_saw_and_chose(self):
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no"), ("P1", "빼기"), ("C2", "이상함", "cups chip"), whole="I like it", tail=["[꼭 답할 것 중 남음] Q3"]),
                          {"C2": "same", "all": "same"})
        self.assertEqual(self.states(), {"r1-Q1": "answered", "r1-Q2": "assumed", "r1-Q3": "open", "r1-Q4": "assumed", "r1-P1": "answered", "r1-C1": "assumed",
                                         "r1-C2": "answered", "r1-all": "answered"}, out)
        q1, q2, q3, whole = self.rows("r1-Q1", "r1-Q2", "r1-Q3", "r1-all")
        self.assertEqual({k: q1[k] for k in ("text", "options", "choice", "pressed", "answer", "round", "item_kind", "asked", "said_by", "seen", "to", "class", "intent")},
                         {"text": "Do we write the opening hours on the door?", "options": ["yes, one line", "no"], "choice": ["no"], "pressed": "yes", "answer": "no", "round": 1,
                          "item_kind": "question", "asked": "user", "said_by": "not known", "seen": ["왜 묻나: why Q1", "추천: yes, one line"], "to": "user", "class": "decision", "intent": INTENT})
        self.assertEqual((q2["choice"], q2["pressed"], q2.get("answer")), (["green", "barley"], "no", None))
        self.assertEqual((q3.get("choice"), q3["seen"][-1]), (None, "추천 (답한 뒤에 보임): the guest"))
        self.assertEqual((whole["item_kind"], whole["reason"], whole["answer"]), ("whole", "I like it", "I like it"))
        self.assertEqual(self.open(), {"r1-Q3"})
        self.assertNotIn("answered_at", q1)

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
        self.assertIn(f"Asked again and answered:\n- {INTENT}-r2-Q1", out)
        # The earlier paste comes once more: what a later round closed stays closed.
        out = self.settle(tea_round(2), pasted(tea_round(2), ("Q1", "(1) yes, one line")))
        self.assertEqual(self.rows("r2-Q1")[0]["state"], "replaced", out)
        self.assertIn(f"Left alone, a later round answered them:\n- {INTENT}-r2-Q1", out)

    def test_an_item_asked_again_needs_the_earlier_one_in_the_store(self):
        again = {**tea_round(3), "questions": [question("Q1", "So?", ["a", "b"], 0, again_of="r2-Q1")], "proposals": [], "criteria": []}
        before = self.changes()
        self.assertIn(f"again_unknown@{INTENT}-r3-Q1", self.settle(again, pasted(again, ("Q1", "(1) a")), fails=True))
        self.assertEqual(self.changes(), before + 1)  # the request alone

    # Decision 4: every word is read by somebody.
    def test_words_without_a_reading_are_refused_and_nothing_is_written(self):
        text = pasted(tea_round(), ("Q1", "(2) no", "ever"), ("Q4", '= "The Kettle"'), whole="good", tail=["also this"])
        before = self.changes()
        err = self.settle(tea_round(), text, {"Q2": "same"}, fails=True)
        for line in ("reading_missing@Q1: → no (pressed: yes); his words: ever", 'reading_missing@Q4: → "The Kettle" (pressed: yes); his words: the answer itself',
                     "reading_missing@all: his words: good also this", "reading_without_words@Q2"):
            self.assertIn(line, err)
        self.assertIn("reading_malformed@Q1", self.settle(tea_round(), text, {"Q1": "agrees", "Q4": "same", "all": "same"}, fails=True))
        self.assertIn("reading_impossible@Q3", self.settle(tea_round(), pasted(tea_round(), ("Q3", "아직 안 정함", "hm")), {"Q3": "same"}, fails=True))
        self.assertEqual((self.rows(), self.changes()), ({}, before + 3))

    def test_a_proposal_taken_out_with_an_order_in_its_note_names_the_request_of_the_order(self):
        text = pasted(tea_round(), ("P1", "빼기", "buy forty cups instead"))
        paste = self.request("a pasted answer")
        self.assertIn(f"adds_itself@{paste}", self.settle(tea_round(), text, {"P1": f"adds: {paste}"}, paste, fails=True))
        self.assertIn("request_unknown@act-rq-none", self.settle(tea_round(), text, {"P1": "adds: act-rq-none"}, paste, fails=True))
        order = self.request("buy forty cups instead", kind="order")
        self.settle(tea_round(), text, {"P1": f"adds: {order}"}, paste)
        row, = self.rows("r1-P1")
        self.assertEqual((row["state"], row["choice"], row["reason"], row["adds"], row["answered_by_request"]), ("answered", ["빼기"], "buy forty cups instead", [order], paste))

    def test_an_order_beside_a_default_that_he_left_alone_does_not_make_the_default_his(self):
        order = self.request("paint the door", kind="order")
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "안 누름, 추천은 (1) yes, one line", "paint the door")), {"Q1": f"adds: {order}"})
        row, = self.rows("r1-Q1")
        self.assertEqual((row["state"], row["pressed"], row["adds"], row["reason"]), ("assumed", "no", [order], "paint the door"))

    def test_a_free_answer_is_kept_word_for_word_once_it_is_read(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q4", '= "The Kettle, and paint it blue"')), {"Q4": "differs: a name and an order in one"})
        row, = self.rows("r1-Q4")
        self.assertEqual((row["state"], row["choice"], row.get("options")), ("open", ["The Kettle, and paint it blue"], None))
        self.settle(tea_round(), pasted(tea_round(), ("Q4", '= "The Kettle"')), {"Q4": "same"})
        row, = self.rows("r1-Q4")
        self.assertEqual((row["state"], row["answer"], row.get("differs")), ("answered", "The Kettle", None))

    def test_a_question_with_several_options_keeps_them_apart(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q2", "(2,3) black / barley")))
        row, = self.rows("r1-Q2")
        self.assertEqual((row["options"], row["choice"], row["answer"]), (["green", "black", "barley"], ["black", "barley"], "black / barley"))

    def test_words_behind_the_open_items_on_the_whole_and_around_the_paste_are_not_lost(self):
        text = pasted(tea_round(), whole="make it warm", tail=["[꼭 답할 것 중 남음] Q3", "#look like a cave"], before="here it is\n", after="\nthanks")
        out = self.settle(tea_round(), text, {"all": "same"})
        row, = self.rows("r1-all")
        self.assertEqual(row["reason"], "make it warm #look like a cave")
        self.assertIn("- words outside the copied text: here it is\n- words outside the copied text: thanks", out)

    def test_a_field_of_the_round_file_that_the_table_does_not_know_is_named(self):
        round_ = tea_round()
        round_["questions"][0]["sound"] = "a bell"
        self.assertIn("Not carried:\n- field sound of the round file", self.settle(round_, pasted(round_)))

    # Decision 5: the same paste, a corrected one, a run that broke.
    def test_the_same_paste_twice_changes_nothing(self):
        text, paste = pasted(tea_round(), ("Q1", "(2) no"), ("C1", "맞음")), self.request("a pasted answer")
        self.assertIn("7 items of round 1; 7 written, 0 stood already", self.settle(tea_round(), text, None, paste))
        for request in (paste, self.request("pasted once more")):
            before = self.changes()
            self.assertIn("7 items of round 1; 0 written, 7 stood already", self.settle(tea_round(), text, None, request))
            self.assertEqual(self.changes(), before)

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

    def test_a_dry_run_says_all_and_writes_nothing(self):
        paste = self.request("a pasted answer")
        before = self.changes()
        out = self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")), None, paste, "--dry-run")
        self.assertIn("7 would be written", out)
        self.assertIn(f"{INTENT}-r1-C1: A guest finds the door alone (assumed", out)
        self.assertEqual((self.rows(), self.changes()), ({}, before))

    # Decision 1: an item for two people.
    def test_an_item_for_two_people_is_two_rows_and_is_decided_when_they_answer_alike(self):
        round_ = tea_round(people={"owner": "the owner", "second": "the other one"})
        round_["questions"][1]["asked"] = "owner"
        self.assertIn("answerer_unknown@answer", self.settle(round_, pasted(round_, ("Q1", "(1) yes, one line")), fails=True))
        out = self.settle(round_, pasted(round_, ("Q1", "(1) yes, one line"), ("C1", "맞음"), who="owner"))
        self.assertIn(f"Waits for the other one:\n- {INTENT}-r1-C1: {INTENT}-r1-C1-second", out)
        self.assertEqual(self.criteria(), {})
        self.assertIn("not_asked_of@Q2", self.settle(round_, pasted(round_, ("Q2", "(1) green"), who="owner").replace("owner", "second").replace("전체 7", "전체 6"), fails=True))
        self.settle(round_, pasted(round_, ("Q1", "(2) no", "it looks poor"), ("C1", "맞음"), who="second"), {"Q1": "same"})
        owner, second = self.rows("r1-Q1-owner", "r1-Q1-second")
        self.assertEqual((owner["state"], owner["choice"], owner["said_by"], owner.get("reason")), ("answered", ["yes, one line"], "owner", None))
        self.assertEqual((second["state"], second["choice"], second["reason"]), ("open", ["no"], "it looks poor"))
        self.assertEqual(second["differs"], "two people answered unlike: owner: yes, one line; second: no")
        self.assertIn("r1-Q1-second", self.open())
        self.assertNotIn("r1-Q2-owner", self.rows())
        self.assertEqual(set(self.criteria()), {"r1-C1-owner", "r1-C2-owner"})
        # The owner comes round to the other answer: both rows are decided, and only they change.
        out = self.settle(round_, pasted(round_, ("Q1", "(2) no"), ("C1", "맞음"), who="owner"))
        self.assertEqual([row["state"] for row in self.rows("r1-Q1-owner", "r1-Q1-second")], ["answered", "answered"], out)
        self.assertEqual(self.rows("r1-Q1-second")[0]["reason"], "it looks poor")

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

    def test_a_lead_draws_a_criterion_from_any_decided_answer(self):
        self.settle(tea_round(), pasted(tea_round(), ("Q1", "(2) no")))
        words = ("criterion", f"{INTENT}-r1-Q1", "--statement", "The door is bare", "--check", "look at it")
        self.assertIn("applied", self.command(*words))
        self.assertIn("already_applied", self.command(*words))
        self.assertIn("question_not_decided", self.command("criterion", f"{INTENT}-r1-Q3", "--statement", "We pour", "--check", "look", fails=True))
        self.assertIn("use_malformed", self.command(*words, "--use", "the door", fails=True))

    # Decision 8: from the criterion to its use, read from the log and never stored.
    def test_the_thread_shows_answer_criterion_change_and_use_after_the_installation(self):
        self.settle(tea_round(), pasted(tea_round(), ("C1", "맞음", "yes please")), {"C1": "same"})
        key = self.criteria()["r1-C1"]["id"]["native_key"]
        out = self.command("thread", f"{INTENT}-r1-C1")
        for line in (f"{INTENT}-r1-C1: answered", "choice: 맞음", "reason: yes please", f"criterion {key}: open", "change: none names it", "use: work:record_request, not counted before an installation"):
            self.assertIn(line, out)
        self.merge(key, "2026-01-01T00:00:00Z")
        before = self.changes()
        out = self.command("thread", f"{INTENT}-r1-C1")
        self.assertRegex(out, r"change: owner/tea#7 landed, installed 2026-01-01T00:00:00Z\n  use: work:record_request, 2 times since 2026-01-01T00:00:00Z: first 20\S+Z, last 20\S+Z")
        self.assertEqual(self.changes(), before)

    def merge(self, criterion, installed):
        """A landed and installed merge that names the criterion. No action writes merge.criteria yet, so the row is put there."""
        fields = {"trunk": self.ref("trunk", "t"), "repository": "owner/tea", "pull_request": 7, "head": "a" * 40, "review": self.ref("review", "r"), "head_branch": "b",
                  "requested_by": "a test", "status": "closed", "outcome": "landed", "queued_at": installed, "installed_at": installed, "criteria": [self.ref("criterion", criterion)]}
        insert_head(self.place / "work.sqlite", "merge", "m-1", fields)


if __name__ == "__main__":
    unittest.main()
