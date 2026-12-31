"""Offline tests of scripts/ap-morning and scripts/ap_morning_words.py (specs/ap/morning.md)."""
from __future__ import annotations

import contextlib
import datetime as dt
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import sys
import tempfile
import threading
import time
import unittest
from pathlib import Path
from unittest import mock

import test_login_alarm as alarm

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-morning"
WORDS = REPO / "scripts" / "ap_morning_words.py"
NAME = "가나다"  # an invented pupil

FAKE_ONT = """#!/usr/bin/env python3
import json, os, sys
fx = json.load(open(os.environ["FAKE_DIR"] + "/store.json"))
q = json.load(sys.stdin)
with open(os.environ["FAKE_DIR"] + "/calls", "a") as f: f.write(sys.argv[1] + "\\n")
if fx is None: sys.exit(1)
def fits(row, w):
    op, a = next(iter(w.items()))
    if op in ("all", "any"): return {"all": all, "any": any}[op](fits(row, x) for x in a)
    v = row.get(a[0]) or ""
    return {"eq": lambda: v == a[1], "in": lambda: v in a[1], "ge": lambda: v >= a[1], "prefix": lambda: v.startswith(a[1])}[op]()
if sys.argv[1] == "log":
    hits, at = [r for r in fx.get("log", []) if r["action_type"] == q["action_type"] and r["at"] >= q["since"]], int(q.get("continuation") or 0)
    hits.sort(key=lambda r: r["at"], reverse=True)
    print(json.dumps({"status": "ok", "result": {"continuation": str(at + 1) if hits[at + 1:] else None, "withheld": fx.get("withheld", 0), "rows": [
        {"action_type": r["action_type"], "actor": {"session": r["pass"]} if r["pass"] else {}, "edits": [{"id": {"native_key": r["key"]}}]} for r in hits[at:at + 1]]}}))
    sys.exit(0)
kind = "request" if sys.argv[1] == "around" else q["object_type"]
hits = [r for r in fx.get(kind, []) if sys.argv[1] == "around" or fits(r, q["where"])]
at = int(q.get("continuation") or 0)
ref = lambda k, v: {"native_key": v} if k == "origin" else v
print(json.dumps({"status": "ok", "result": {"continuation": str(at + 2) if hits[at + 2:] else None, "objects": [
    {"id": {"native_key": r["key"]}, "head": {"fields": {k: {"kind": "value", "value": ref(k, v)} for k, v in r.items() if k != "key"}}}
    for r in hits[at:at + 2]]}}))
"""
FAKE_JOURNALCTL = """#!/usr/bin/env python3
import json, os, sys
unit = next(a for a in sys.argv if a.startswith("UNIT="))[5:].removesuffix(".service")
end = json.load(open(os.environ["FAKE_DIR"] + "/copies.json")).get(unit)
if end: print(json.dumps({"MESSAGE": "Starting"})); print(json.dumps({"JOB_RESULT": end}))
"""


def load(path):
    loader = importlib.machinery.SourceFileLoader(path.name.replace("-", "_").replace(".", "_"), str(path))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


def ago(hours):
    return dt.datetime.fromtimestamp(time.time() - hours * 3600, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


class Morning(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)
        for name, code in (("ont", FAKE_ONT), ("journalctl", FAKE_JOURNALCTL)):
            (self.dir / name).write_text(code)
            (self.dir / name).chmod(0o755)
        self.put("roster.json", [{"student_name": NAME, "student_id": "s-77"}])
        self.put("copies.json", dict.fromkeys(("ont-backup", "ont-backup-academy", "ap-pg-dump", "ap-live-copy", "ap-private-copy"), "done"))
        now = int(time.time())
        self.put("usage.json", {"accounts": [{"runtime": "claude", "windows": [{"window": "seven_day", "samples": [
            [now - 86400, 90.0], [now - 50000, 96.0], [now - 40000, 1.0], [now - 60, 7.0]]}]}]})
        self.put("alerts.json", {})
        self.put("cost.json", {"last_good": {"at_ts": now - 60, "net": -0.0002, "credits": {"trial": {"left": 109447.3, "expires_ts": 1804550400}}}})
        self.put("watch.log", {"at": time.strftime("%Y-%m-%dT%H:%M:%SZ", time.gmtime(now - 60)), "credit_krw": 403070, "until_90_krw": 65186, "fixed_daily_krw": 938})
        self.store = {
            "intent": [{"key": "edu-lesson-screen", "status": "confirmed", "origin": "r1"}, {"key": "host-user-cleanup", "status": "draft", "origin": "r2"},
                       {"key": "studio-music-art", "status": "confirmed", "origin": "r1"}, {"key": "old", "status": "met", "closed_at": ago(3)},
                       {"key": "older", "status": "met", "closed_at": ago(300)}],
            "request": [{"key": "r1", "said_at": "2026-12-23T06:20:49Z", "words": "x"}, {"key": "r2", "said_at": "2026-12-09T16:00:00Z", "words": "x"}],
            "merge": [{"key": "m1", "repository": "o/academy-platform", "outcome": "landed", "closed_at": ago(2), "installed_at": ago(1)},
                      {"key": "m2", "repository": "o/studio", "outcome": "landed", "closed_at": ago(2)},
                      {"key": "m3", "repository": "o/studio", "outcome": "conflict", "closed_at": ago(2)}],
            "finding": [self.finding("f1", "watch:services", 2, "open"), self.finding("f2", "watch:services", 2, "closed"),
                        self.finding("f3", "lead", 200, "open"), self.finding("f4", "lead", 2, "dismissed"),
                        self.finding("f5", "lead", 200, "planned")],
            "question": [{"key": "q-cap-1", "state": "open", "to": "user", "class": "decision", "text": "confirm", "asked_at": ago(9)}],
        }
        self.mcp = alarm._FakeMcpState()
        self.srv, self.url = alarm._start_fake_mcp(self.mcp)
        self.addCleanup(self.srv.server_close)
        self.addCleanup(self.srv.shutdown)
        self.put("token", "tok-synthetic")
        self.put("config.json", {"token_file": str(self.dir / "token"), "to": "owner-box-dest", "mailboxResourceId": "mb-1"})

    @staticmethod
    def finding(key, detector, hours, state, summary="English", severity="act"):
        return {"key": key, "detector": detector, "first_seen_at": ago(hours), "state": state, "severity": severity, "summary": summary}

    def put(self, name, value):
        (self.dir / name).write_text(json.dumps(value))
        (self.dir / name).chmod(0o600)

    def run_it(self, *flags, runs=1):
        self.put("store.json", self.store)
        codes = []
        real, out = os.fstat, io.StringIO()

        def as_root(fd):
            st = list(real(fd))
            return os.stat_result(st[:4] + [0] + st[5:])
        env = {"PATH": f"{self.dir}:{os.environ['PATH']}", "FAKE_DIR": str(self.dir)}
        with mock.patch.dict(os.environ, env), mock.patch.object(os, "fstat", as_root), contextlib.redirect_stdout(out):
            argv = ["--config", str(self.dir / "config.json"), "--mcp-url", self.url, "--state-dir", str(self.dir / "state"),
                    "--usage", str(self.dir / "usage.json"), "--cost", str(self.dir / "cost.json"), "--roster", str(self.dir / "roster.json"),
                    "--watch", str(self.dir / "alerts.json"), *flags]
            if runs == 1:
                return load(SCRIPT).main(argv), out.getvalue()
            threads = [threading.Thread(target=lambda: codes.append(load(SCRIPT).main(argv))) for _ in range(runs)]
            for each in threads:
                each.start()
            for each in threads:
                each.join()
        return codes, out.getvalue()

    def reading(self):
        return json.loads(self.run_it()[1])

    def mails(self):
        return [c["params"]["arguments"] for c in self.mcp.calls if c["method"] == "tools/call" and c["params"]["name"] == "send_email"]

    # spec: specs/ap/morning.md#R1
    # spec: specs/ap/morning.md#R6
    def test_one_mail_a_day_and_no_blind_second_try(self):
        self.mcp.fail_code = 403
        self.assertEqual(self.run_it("--send")[0], 1)
        self.mcp.fail_code = 0
        code, out = self.run_it("--send")
        self.assertEqual((code, len(self.mails())), (0, 1), out)
        self.assertIn("메일 봤어", self.mails()[0]["text"])
        self.assertEqual(self.run_it("--send")[0], 0)
        self.assertEqual(len(self.mails()), 1)
        kept = (self.dir / "state" / "state.json").read_text()
        for text in (out, kept):
            for private in ("tok-synthetic", "owner-box-dest", "하실"):
                self.assertNotIn(private, text)

    # spec: specs/ap/morning.md#R1
    def test_only_a_fault_in_the_sending_call_is_unclear(self):
        self.mcp.fail_code = 502  # at the first call: nothing has left
        self.assertEqual(self.run_it("--send")[0], 1)
        self.mcp.fail_code = 0
        self.mcp.send_email_wrapped = {"status": 422, "body": {}}
        self.assertEqual(self.run_it("--send")[0], 1)
        at_send = property(lambda s: 502 if s.calls[-1].get("params", {}).get("name") == "send_email" else 0)
        for n, fault in enumerate((mock.patch.object(type(self.mcp), "fail_code", at_send, create=True),
                                   mock.patch.object(self.mcp, "send_email_wrapped", {"status": 502, "body": {}})), 2):
            with fault:
                self.assertEqual(self.run_it("--send")[0], 3)
            self.assertEqual(self.run_it("--send"), (3, '{"mail": "none", "code": "unclear_read_the_mailbox"}\n'))
            self.assertEqual(len(self.mails()), n)
            (self.dir / "state" / "state.json").unlink()

    # spec: specs/ap/morning.md#R1
    def test_an_answer_that_is_no_refusal_is_never_a_second_mail(self):
        at_send = lambda s: s.calls[-1].get("params", {}).get("name") == "send_email"
        real = json.dumps

        def error_answer(o, **kw):  # the server took the call and answers with an error, or with nothing in it
            return real({k: v for k, v in o.items() if k != "result"} | self.answer if "jsonrpc" in o and at_send(self.mcp) else o, **kw)
        faults = [mock.patch.object(type(self.mcp), "redirect_code", property(lambda s: 303 if at_send(s) else 0), create=True)]
        faults += [mock.patch.object(alarm.json, "dumps", error_answer)] * 3
        answers = [{}, {"error": {"code": -32603}}, {}, {"result": {"isError": True, "content": []}}]
        for n, (fault, self.answer) in enumerate(zip(faults, answers), 1):
            with self.subTest(n), fault:
                self.assertEqual(self.run_it("--send")[0], 3)
            self.assertEqual(self.run_it("--send"), (3, '{"mail": "none", "code": "unclear_read_the_mailbox"}\n'))
            self.assertEqual(len(self.mails()), n)
            (self.dir / "state" / "state.json").unlink()

    # spec: specs/ap/morning.md#R1
    def test_two_runs_at_once_send_one_mail(self):
        codes, out = self.run_it("--send", runs=2)
        self.assertEqual((codes, len(self.mails())), ([0, 0], 1), out)

    def morning(self, day):
        with mock.patch.object(time, "time", lambda: dt.datetime.fromisoformat(day + "T22:00:05+00:00").timestamp()):
            self.run_it("--send")
        return self.mails()[-1]["text"]

    # spec: specs/ap/morning.md#R4
    def test_his_word_before_nine_in_korea_is_heard(self):
        self.store["request"].append({"key": "old", "words": "메일 봤어", "said_at": "2026-12-30T14:59:00Z"})
        self.assertIn("→ 메일 봤어", self.morning("2026-12-30"))
        self.store["request"].append({"key": "r3", "words": "메일 봤어", "said_at": "2026-12-30T22:30:00Z"})
        self.assertNotIn("메일 봤어", self.morning("2026-12-31"))

    # spec: specs/ap/morning.md#R2
    def test_what_a_silent_morning_missed_comes_in_the_next_mail(self):
        self.morning("2026-12-30")
        told = "어제 저녁 수업 화면이 이십 분 동안 열리지 않았습니다."
        row = {**self.finding("t1", "owner:told", 0, "open", told, "info"), "first_seen_at": "2026-12-31T10:00:00Z"}
        store, self.store = self.store, None
        self.assertIn("읽지 못했습니다", self.morning("2026-12-31"))
        self.store = {**store, "finding": [row]}
        (self.dir / "roster.json").rename(self.dir / "away")
        self.assertIn("그 밖에 1가지", self.morning("2027-01-01"))
        (self.dir / "away").rename(self.dir / "roster.json")
        self.assertIn(told, self.morning("2027-01-02"))
        self.assertNotIn(told, self.morning("2027-01-03"))  # the bill, unread on each of these days, holds nothing back

    # spec: specs/ap/morning.md#R3
    def test_a_name_of_any_roster_file_is_not_said(self):
        said, named = "어제 저녁 수업 화면이 이십 분 동안 열리지 않았습니다.", "가상셋째 학생이 어제 저녁 수업에 오지 않았습니다."
        self.store = {**self.store, "finding": [
            {**self.finding(key, "owner:told", 0, "open", text, "info"), "first_seen_at": "2026-12-31T10:00:00Z"}
            for key, text in (("t1", said), ("t2", named))]}
        self.put("roster-lms.json", [{"student_name": "가상셋째"}])
        text = self.morning("2026-12-31")
        self.assertIn(said, text)
        self.assertNotIn("가상셋째", text)
        self.assertIn("그 밖에 1가지", text)

    # spec: specs/ap/morning.md#R2
    def test_the_reading_counts_what_the_rows_say(self):
        self.put("copies.json", {"ont-backup": "done", "ap-live-copy": "failed"})
        r = self.reading()
        self.assertEqual(r["errors"], [])
        self.assertEqual(r["left"], {"total": 3, "done": 1, "dropped": 0, "areas": {"lesson": 1, "server": 1, "studio": 1},
                                     "oldest": {"key": "host-user-cleanup", "since": "2026-12-10"}})
        self.assertEqual(r["trouble"], {"new": 2, "fixed": 1, "open": 3, "kinds": [["watch:services", 1]], "login": None, "told": []})
        self.assertEqual(r["landed"], {"lesson": [1, 0], "studio": [0, 1]})
        self.assertEqual(r["copies"], {"ok": ["ont-backup"], "bad": ["ap-live-copy"], "unknown": ["ont-backup-academy", "ap-pg-dump", "ap-private-copy"]})
        self.assertEqual(r["usage"], {"pct": 12, "before": None})
        spare = r["cost"].pop("spare")
        self.assertEqual(r["cost"], {"beyond": 0, "left": 109447, "until": "2027-03-09", "to_90": 65186})
        self.assertAlmostEqual(spare, 65186 + 40307 - 938 * (1804550400 - time.time()) / 86400, delta=3)
        self.assertEqual(set((self.dir / "calls").read_text().split()), {"search", "around", "log"})

    def told(self, *findings, back=(), let_go=()):
        """The trouble of the reading and the mail. Each pass of ap watch has its own session: one reopens what came back, a later one
        closes it; but a dismissal that ends (let_go) is reopened and closed by one pass (specs/ap/watch.md R5)."""
        self.store["finding"] = list(findings)
        rows = [("reopen_finding", key, ago(hours), f"ww-back-{hours}") for key, hours in back]
        rows += [("close_finding", f["key"], f["ended_at"], "ww-later") for f in findings if "ended_at" in f and f["key"] not in dict(let_go)]
        rows += [(act, key, ago(hours), f"ww-end-{hours}") for key, hours in let_go for act in ("reopen_finding", "close_finding")]
        self.store["log"] = [dict(zip(("action_type", "key", "at", "pass"), row)) for row in rows]
        return self.reading()["trouble"], self.run_it("--text")[1]

    # spec: specs/ap/morning.md#R2
    def test_a_problem_that_came_back_is_new_again(self):
        old = [self.finding("back", "watch:services", 900, "open"), {**self.finding("again", "watch:services", 900, "closed"), "ended_at": ago(1)},
               self.finding("before", "watch:checks", 900, "open"), {**self.finding("ended", "watch:checks", 900, "closed"), "ended_at": ago(1)}]
        trouble, text = self.told(*old, back=(("back", 2), ("again", 3), ("again", 2), ("before", 90)))
        self.assertEqual((trouble["new"], trouble["fixed"], trouble["open"], trouble["kinds"]), (2, 1, 2, [["watch:services", 1]]))
        self.assertIn("새 문제 2 ·", text)
        self.store["withheld"] = 1  # a log that is not shown whole is not read
        self.assertIsNone(self.reading()["trouble"])

    # spec: specs/ap/morning.md#R2
    def test_a_dismissal_that_ends_is_no_new_problem(self):
        for hours in (500, 5):  # dismissed long ago; first seen and dismissed in the time
            row = {**self.finding("d", "watch:services", hours, "closed"), "ended_at": ago(2)}
            trouble, text = self.told(row, let_go=(("d", 2),))
            self.assertEqual((trouble["new"], trouble["fixed"]), (0, 0))
            self.assertIn("새 문제 0 ·", text)

    # spec: specs/ap/morning.md#R2
    def test_a_problem_that_comes_back_after_its_dismissal_ended_is_new(self):
        row = {**self.finding("d", "watch:services", 500, "open"), "ended_at": ago(3)}
        self.assertEqual(self.told(row, back=(("d", 1),), let_go=(("d", 3),))[0]["new"], 1)
        for act in self.store["log"]:  # an agent without a session that reopens and closes is no pass of ap watch
            act["pass"] = None
        self.assertEqual(self.reading()["trouble"]["new"], 1)

    # spec: specs/ap/morning.md#R5
    def test_a_login_path_that_changed_a_second_time(self):
        _, text = self.told(self.finding("l", "watch:login", 900, "open", severity="urgent"), back=(("l", 2),))
        self.assertIn("새 문제 1 ·", text)
        self.assertIn("서버 로그인 설정이 바뀌었거나", text)

    # spec: specs/ap/morning.md#R5
    def test_a_login_path_changed_and_put_back_within_the_day(self):
        for hours in (3, 900):  # its first time, and one that came back
            row = {**self.finding("l", "watch:login", hours, "closed", severity="urgent"), "ended_at": ago(1)}
            _, text = self.told(row, back=(("l", 2),) if hours == 900 else ())
            self.assertIn("새 문제 1건(1건 고침)", text)
            self.assertIn("서버 로그인 설정이 한때 바뀌었거나", text)
        self.assertNotIn("로그인 설정", self.told({**row, "ended_at": ago(300)})[1])

    # spec: specs/ap/morning.md#R5
    def test_a_login_path_still_changed_since_an_earlier_day(self):
        _, text = self.told(self.finding("l", "watch:login", 60, "open", severity="urgent"))
        self.assertIn("서버 로그인 설정이 바뀌었거나", text)
        self.assertIn("\n그 밖에 지난 하루 새로 생긴 문제는 없습니다. 전부터 못 고친 문제는 1건입니다.", text)

    # spec: specs/ap/morning.md#R2
    # spec: specs/ap/morning.md#R5
    def test_nothing_new_is_not_said_while_nobody_looks(self):
        os.utime(self.dir / "alerts.json", (time.time() - 7200,) * 2)
        _, text = self.told(self.finding("f", "watch:checks", 60, "open"))
        self.assertIn("새 문제 못 읽음 ·", text)
        self.assertIn("프로그램이 멈춰 있어", text)
        self.assertNotIn("새로 생긴 문제는 없습니다", text)
        self.assertEqual(self.run_it("--send")[0], 2)

    # spec: specs/ap/morning.md#R2
    # spec: specs/ap/morning.md#R5
    def test_the_mail_says_whether_the_credit_carries_the_fixed_cost(self):
        words, base = load(WORDS), {"beyond": 0, "left": 105981, "until": "2027-03-09"}
        text = lambda **more: words.render({"hours": 24, "always": [], "cost": base | more})[1]
        self.assertIn("끝나는 날까지 빼도 41,377원이 남습니다. 크레딧의 90%까지는 65,186원 남았습니다.", text(spare=41377, to_90=65186))
        self.assertIn("고정비만으로도 5,000원이 모자랍니다. 크레딧의 90%를 이미 넘었습니다.", text(spare=-5000, to_90=-10))
        self.assertNotIn("고정비", text())
        soon = time.time() + 7200
        self.put("cost.json", {"last_good": {"at_ts": time.time() - 60, "net": 0, "credits": {"trial": {"left": 41000.0, "expires_ts": soon}}}})
        self.assertEqual(set(self.reading()["cost"]), {"beyond", "left", "until"}, "on its last day the watch counts the credit as nothing")
        (self.dir / "watch.log").write_text(json.dumps({"at": "2026-01-01T00:00:00Z", "credit_krw": 1, "until_90_krw": 1, "fixed_daily_krw": 1}))
        self.assertIsNone(self.reading()["cost"], "an old line is not read as today's")

    # spec: specs/ap/morning.md#R3
    def test_a_withdrawn_sentence_is_not_said_and_a_reminder_keeps_its_line(self):
        said = "어제 저녁 수업 화면이 이십 분 동안 열리지 않았습니다."
        trouble, _ = self.told(self.finding("t", "owner:told", 2, "dismissed", said, "info"))
        self.assertEqual(trouble["told"], [])
        words = load(WORDS)
        for key, (say, reply) in words.QUESTIONS.items():
            self.assertIn(f"- {say} → {reply}\n" if reply else f"- {say}\n", words.render({"hours": 24, "always": [{"key": key}]})[1] + "\n")

    # spec: specs/ap/morning.md#R1
    # spec: specs/ap/morning.md#R5
    def test_a_silent_store_is_said_and_the_mail_still_leaves(self):
        self.store = None
        (self.dir / "cost.json").unlink()
        code, out = self.run_it("--send")
        text = self.mails()[0]["text"]
        self.assertEqual(code, 2, out)
        self.assertIn("할 일 목록이 열리지 않습니다", text)
        self.assertIn("오늘은 세지 못했습니다", text)
        self.assertNotIn("없습니다.", text)

    # spec: specs/ap/morning.md#R3
    # spec: specs/ap/morning.md#R6
    def test_only_a_safe_korean_sentence_is_said(self):
        good = "동생분이 요일을 바꾸면 차량 명단도 함께 바뀝니다."
        bad = (f"{NAME} 학생의 숙제를 다시 볼 수 있습니다.", "문의는 010 1234 5678 번으로 하시면 됩니다.", "이번 달 수강료는 30만 원입니다.",
               "This page is ready.", "주소는 https://x.y 입니다 여기를 누르시면 됩니다.", "길다 " * 40,
               "이번 달 수강료는 300,000 원입니다.", "교재 값은 한 권에 5천 원입니다.", "수강료가 삼십만 원으로 바뀝니다.", "이번 달에 낼 돈은 30 만입니다.",
               "문의는 010.1234.5678 번으로 하시면 됩니다.", "문의는 010 - 1234 - 5678 번입니다.", "자세한 것은 example.com 에서 보시면 됩니다.")
        self.store["finding"] += [self.finding(f"n{i}", "owner:new", 1, "open", s, "info") for i, s in enumerate((good, *bad))]
        self.assertEqual(self.reading()["new"], [good] + [None] * len(bad))
        text = self.run_it("--text")[1]
        self.assertIn(good, text)
        self.assertIn(f"그 밖에 {len(bad)}가지", text)
        (self.dir / "roster.json").unlink()
        self.assertNotIn(good, self.run_it("--text")[1])

    # spec: specs/ap/morning.md#R4
    def test_one_question_in_turn_the_due_one_first_and_never_a_cap(self):
        self.assertEqual(self.reading()["ask"], {"waiting": 1, "key": "first-mail"})
        self.store["request"].append({"key": "r3", "words": "메일 봤어", "said_at": ago(0)})
        self.assertEqual(self.reading()["ask"], {"waiting": 0})
        ask = {"state": "open", "to": "user", "class": "decision", "asked_at": ago(50)}
        self.store["question"] += [{"key": "a", "text": "Is it so?", **ask}, {"key": "b", "text": "새 화면을 계속 쓰시겠습니까?", "command": "새 화면 계속", **ask},
                                   {"key": "c", "text": "인쇄를 두 장씩 할까요?", "command": "두 장씩", "due_at": ago(-5), **ask},
                                   {"key": "d", "text": "동생분께 한번 여쭈어 주십시오.", **ask, "class": "reminder"}]
        r = self.reading()
        self.assertEqual((r["ask"]["waiting"], r["ask"]["key"], r["ask"]["reply"]), (3, "c", "두 장씩"))
        self.assertEqual(r["always"], [{"key": "d", "say": "동생분께 한번 여쭈어 주십시오."}])
        del self.store["question"][3]
        self.assertEqual(self.reading()["ask"]["key"], "b")

    # spec: specs/ap/morning.md#R5
    def test_a_crowded_morning_keeps_what_matters_in_600_characters(self):
        words, long = load(WORDS), "가나다라마바사아자차 " * 8
        r = {"day": "2027-01-02", "hours": 24, "ask": {"waiting": 4, "key": "x", "say": long, "reply": "그렇게 해"}, "new": [long] * 5,
             "landed": {a: [9, 9] for a, _ in words.AREAS}, "trouble": {"new": 40, "fixed": 3, "open": 90, "kinds": [["watch:ci", 20], ["lead", 17]], "told": [long] * 3},
             "copies": {"ok": [], "bad": list(words.COPIES), "unknown": []}, "left": {"total": 25, "done": 1, "dropped": 1, "areas": {"server": 25},
                                                                                     "oldest": {"key": "ci-loop", "since": "2026-12-27"}},
             "usage": {"pct": 12, "before": 15}, "cost": {"beyond": 0, "left": 109447, "until": "2027-03-09", "to_90": 65186, "spare": 41377}, "always": [{"key": str(i), "say": long} for i in range(5)]}
        subject, text = words.render(r)
        self.assertLessEqual(len(text), words.LIMIT)
        for must in ("→ 그렇게 해", "사본 뜨기가 실패했습니다", "새 문제 40건", "맡기신 일 25가지", "줄을 뺐습니다"):
            self.assertIn(must, text)
        self.assertEqual(subject, "하실 일 1 · 새 문제 있음 · 남은 일 25")
        self.assertEqual(words.render({**r, "ask": None, "always": None})[0], "하실 일 못 읽음 · 새 문제 있음 · 남은 일 25")

    # spec: specs/ap/morning.md#R5
    def test_subject_and_body_agree_on_what_is_new(self):
        words, quiet = load(WORDS), {"new": 0, "fixed": 0, "open": 3, "kinds": [], "told": []}
        fine, told = {"ok": list(words.COPIES), "bad": [], "unknown": []}, "어제 저녁 수업 화면이 이십 분 동안 열리지 않았습니다."
        bad, lost = {**fine, "bad": ["ap-live-copy"]}, {**fine, "unknown": ["ap-pg-dump"]}
        none, rest = "\n지난 하루 새로 생긴 문제는 없습니다.", "\n그 밖에 지난 하루 새로 생긴 문제는 없습니다."
        for trouble, copies, subject, line in ((quiet, fine, "0", none), (quiet, bad, "있음", rest), ({**quiet, "told": [told]}, fine, "있음", rest),
                                               ({**quiet, "told": [None]}, fine, "있음", rest), (quiet, None, "못 읽음", rest), (quiet, lost, "못 읽음", rest),
                                               ({**quiet, "new": 2}, fine, "2", "새 문제 2건"), ({**quiet, "new": 2}, bad, "있음", "새 문제 2건"),
                                               (None, bad, "있음", "다른 문제가 있었는지는 읽지 못했습니다."), (None, fine, "못 읽음", "읽지 못했습니다.")):
            with self.subTest(trouble=trouble, copies=copies):
                head, text = words.render({"hours": 24, "trouble": trouble, "copies": copies})
                self.assertIn(f" · 새 문제 {subject} · ", head)
                self.assertIn(line, text)

    # spec: specs/ap/morning.md#R5
    def test_a_problem_is_named_as_what_it_is_or_as_unknown(self):
        words = load(WORDS)
        found = re.findall(r"DETECTORS: .*?= \[(.*?)\];|PASS_ORDER: .*?= \[(.*?)\];", (REPO / "crates/ap/src/watch.rs").read_text(), re.S)
        names = re.findall(r'"([a-z]+)"', "".join(a + b for a, b in found))
        self.assertIn("holds", names)
        for name in names:
            self.assertNotIn(words.trouble_name(f"watch:{name}"), (words.UNKNOWN, words.trouble_name("lead")), name)
        for other in ("watch:newcomer", "page writer x", "ap-unit"):
            self.assertEqual(words.trouble_name(other), words.UNKNOWN)

    # spec: specs/ap/morning.md#R5
    def test_a_changed_login_is_said_on_the_fullest_morning(self):
        words, long = load(WORDS), "가나다라마바사아자차 " * 8
        kinds = [["lead", 9], ["watch:checks", 8], ["watch:drift", 7], ["watch:login", 1]]
        text = words.render({"hours": 24, "new": [long] * 5, "copies": None, "always": [{"key": str(i), "say": long} for i in range(5)],
                             "trouble": {"new": 25, "fixed": 0, "open": 90, "kinds": kinds, "login": "live", "told": [long] * 3}})[1]
        self.assertIn("줄을 뺐습니다", text)
        self.assertIn("서버 로그인 설정이 바뀌었거나", text)


if __name__ == "__main__":
    sys.exit(unittest.main())
