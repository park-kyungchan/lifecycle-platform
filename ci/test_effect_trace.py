"""Tests for scripts/ap-effect-trace (specs/ap/effect-trace.md)."""
import datetime as dt
import json
import os
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-effect-trace"
HEADER = "Places where an id stands. They do not prove who acted."


def _iso(ts):
    return dt.datetime.fromtimestamp(ts, dt.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")


def _write_jsonl(path, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    with path.open("w", encoding="utf-8") as fh:
        for row in rows:
            fh.write((row if isinstance(row, str) else json.dumps(row)) + "\n")


class EffectTraceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="effect-trace-test.")
        self.root = Path(self.tmp.name)
        self.now = time.time()
        self.t_act = self.now - 300
        self.claude = self.root / "claude"
        self.claude.mkdir()
        self.agy = self.root / "agy-home"
        self.brain = self.agy / ".gemini" / "antigravity-cli" / "brain"
        self.phone = self.root / "approvals-log.jsonl"
        self.line_db = self.root / "queue.sqlite"
        self.edu = self.root / "attempts.jsonl"

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self, *extra, env=None):
        cmd = [
            sys.executable, "-I", "-B", str(SCRIPT),
            "--phone-journal", str(self.phone),
            "--line-db", str(self.line_db),
            "--edu-attempts", str(self.edu),
            "--claude-dir", str(self.claude),
            "--agy-home", str(self.agy),
            *extra,
        ]
        return subprocess.run(cmd, capture_output=True, text=True, env=env, check=False)

    def _make_line_db(self, rows, wal=False, drop_shm=False):
        conn = sqlite3.connect(self.line_db)
        if wal:
            conn.execute("PRAGMA journal_mode=WAL")
        conn.execute(
            "CREATE TABLE outbound_messages ("
            "send_id TEXT, source_id TEXT, text_preview TEXT, sent_at INTEGER, state TEXT)"
        )
        conn.executemany("INSERT INTO outbound_messages VALUES (?, ?, ?, ?, ?)", rows)
        conn.commit()
        if wal and drop_shm:
            # Hold a clean WAL snapshot without closing in DELETE mode.
            shm = Path(str(self.line_db) + "-shm")
            wal_p = Path(str(self.line_db) + "-wal")
            conn.execute("PRAGMA wal_autocheckpoint=0")
            conn.execute("INSERT INTO outbound_messages VALUES (?, ?, ?, ?, ?)",
                         ("lnwal0001", "src-secret-wal", "secret-wal-text", int(self.t_act * 1000), "sent"))
            conn.commit()
            wal_bytes = wal_p.read_bytes()
            conn.close()
            wal_p.write_bytes(wal_bytes)
            if shm.exists():
                shm.unlink()
            return
        if not wal:
            conn.close()
        return conn

    def _human(self, ts, text, **extra):
        return {
            "type": "user",
            "timestamp": _iso(ts),
            "origin": {"kind": "human"},
            "message": {"content": text},
            **extra,
        }

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    def test_three_ledgers_and_readonly_line_db_without_pii(self):
        # Phone journal has sent, not_sent, unknown, and missing id; proposals.json is never read.
        (self.root / "approvals.json").write_text("{broken json never read", encoding="utf-8")
        _write_jsonl(self.phone, [
            {"kind": "sms", "id": "phsent001", "op": "use", "t": _iso(self.t_act - 2)},
            {"kind": "sms", "id": "phsent001", "op": "result", "sent": True, "t": _iso(self.t_act)},
            {"kind": "kakao", "id": "phrej0002", "op": "decide", "decision": "reject", "t": _iso(self.t_act + 1)},
            {"kind": "sms", "id": "phopen003", "op": "use", "t": _iso(self.t_act + 2)},
            {"kind": "sms", "op": "result", "sent": False, "t": _iso(self.t_act + 3)},
        ])
        self._make_line_db([
            ("lnsent001", "secret-line-receiver", "secret-line-body", int((self.t_act + 4) * 1000), "sent"),
            ("lnref0002", "secret-line-recv2", "secret-line-body2", int((self.t_act + 5) * 1000), "refused"),
            (None, "secret-line-recv3", "secret-line-body3", int((self.t_act + 6) * 1000), "sending"),
        ])
        _write_jsonl(self.edu, [
            {"kind": "attempt", "attemptId": "edok00001", "tool": "send_alimtalk", "state": "persisted", "at": _iso(self.t_act + 7), "studentKey": "secret-student-key"},
            {"kind": "attempt", "attemptId": "edno00002", "tool": "print_paper", "state": "absent", "settledBy": "readback", "at": _iso(self.t_act + 8), "targets": ["secret-target"]},
            {"kind": "attempt", "attemptId": "edun00003", "tool": "lms_write", "state": "open", "step": "write_dispatched", "at": _iso(self.t_act + 9)},
        ])

        p = self._run("--json")
        self.assertEqual(p.returncode, 0, p.stderr)
        data = json.loads(p.stdout)
        self.assertEqual(data["header"], HEADER)
        by_id = {(a["channel"], a["id"]): a for a in data["acts"]}
        self.assertEqual(by_id[("sms", "phsent001")]["end"], "sent")
        self.assertEqual(by_id[("kakao", "phrej0002")]["end"], "not_sent")
        self.assertEqual(by_id[("sms", "phopen003")]["end"], "unknown")
        self.assertEqual(by_id[("sms", "missing")]["end"], "not_sent")
        self.assertEqual(by_id[("line", "lnsent001")]["end"], "sent")
        self.assertEqual(by_id[("line", "lnref0002")]["end"], "not_sent")
        self.assertEqual(by_id[("line", "missing")]["end"], "unknown")
        self.assertEqual(by_id[("alimtalk", "edok00001")]["end"], "sent")
        self.assertEqual(by_id[("print", "edno00002")]["end"], "not_sent")
        self.assertEqual(by_id[("lms", "edun00003")]["end"], "unknown")
        # Sorted newest first.
        times = [a["time"] for a in data["acts"]]
        self.assertEqual(times, sorted(times, reverse=True))
        # No receiver, student key, or message body anywhere.
        for leak in ("secret-line-receiver", "secret-line-body", "secret-student-key", "secret-target"):
            self.assertNotIn(leak, p.stdout)
        self.assertFalse(any("phone-proposals" in u for u in data["unreadable"]))

    # spec: specs/ap/effect-trace.md#R1
    def test_line_db_wal_with_and_without_shm(self):
        conn = self._make_line_db(
            [("lnbase001", "rcv-a", "txt-a", int(self.t_act * 1000), "sent")],
            wal=True,
        )
        conn.execute(
            "INSERT INTO outbound_messages VALUES (?, ?, ?, ?, ?)",
            ("lnlive002", "rcv-b", "txt-b", int((self.t_act + 1) * 1000), "sent"),
        )
        conn.commit()
        try:
            p = self._run("--json")
        finally:
            conn.close()
        self.assertEqual(p.returncode, 0, p.stderr)
        ids = {a["id"] for a in json.loads(p.stdout)["acts"]}
        self.assertIn("lnlive002", ids)

        # Now test non-empty -wal without -shm warns without failing.
        for suf in ("", "-wal", "-shm"):
            p_db = Path(str(self.line_db) + suf)
            if p_db.exists():
                p_db.unlink()
        self._make_line_db(
            [("lnbase003", "rcv-c", "txt-c", int(self.t_act * 1000), "sent")],
            wal=True, drop_shm=True,
        )
        p2 = self._run("--json")
        self.assertEqual(p2.returncode, 0, p2.stderr)
        self.assertTrue(any("non-empty -wal without -shm" in u for u in json.loads(p2.stdout)["unreadable"]))

    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    def test_found_in_tool_call_input_and_output_with_person_rules(self):
        _write_jsonl(self.phone, [
            {"kind": "sms", "id": "idinput01", "op": "result", "sent": True, "t": _iso(self.t_act)},
            {"kind": "sms", "id": "idoutp002", "op": "result", "sent": True, "t": _iso(self.t_act + 1)},
        ])
        sfile = self.claude / "projA" / "sess-one.jsonl"
        _write_jsonl(sfile, [
            self._human(self.t_act - 60, "secret-first-words"),
            self._human(self.t_act - 50, "<cross-session-message>ignored peer</cross-session-message>"),
            self._human(self.t_act - 45, "<task-notification>ignored env</task-notification>"),
            self._human(self.t_act - 40, "ignored meta", isMeta=True),
            self._human(self.t_act - 35, "ignored side", isSidechain=True),
            self._human(self.t_act - 30, "ignored headless", entrypoint="sdk"),
            {"type": "attachment", "timestamp": _iso(self.t_act - 20), "attachment": {"type": "queued_command", "origin": {"kind": "human"}, "prompt": "secret-queued-words"}},
            self._human(self.t_act - 15, "secret-third-words"),
            self._human(self.t_act - 10, "secret-fourth-words"),
            {"type": "assistant", "timestamp": _iso(self.t_act - 5), "message": {"content": [{"type": "tool_use", "name": "send", "input": {"id": "idinput01"}}]}},
            {"type": "user", "timestamp": _iso(self.t_act - 2), "message": {"content": [{"type": "tool_result", "content": "sent id=idoutp002"}]}},
        ])
        p = self._run()
        self.assertEqual(p.returncode, 0, p.stderr)
        out = p.stdout
        self.assertTrue(out.startswith(HEADER + "\n"))
        self.assertIn(f"  {sfile} L10 {_iso(self.t_act - 5)}", out)
        self.assertIn(f"  {sfile} L11 {_iso(self.t_act - 2)}", out)
        # Last three valid human messages above L10 are L7, L8, L9 (never peer/env/meta/sidechain/headless/L1).
        self.assertIn(f"  messages of a person above it in that file: L7 {_iso(self.t_act - 20)}, L8 {_iso(self.t_act - 15)}, L9 {_iso(self.t_act - 10)}", out)
        for secret in ("secret-first-words", "secret-queued-words", "secret-third-words", "secret-fourth-words"):
            self.assertNotIn(secret, out)

    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    def test_subagent_record_names_session_and_omits_messages(self):
        _write_jsonl(self.phone, [{"kind": "sms", "id": "idsub0001", "op": "result", "sent": True, "t": _iso(self.t_act)}])
        parent = self.claude / "projB" / "sess-parent.jsonl"
        sub = self.claude / "projB" / "sess-parent" / "subagents" / "agent-x.jsonl"
        _write_jsonl(parent, [self._human(self.t_act - 30, "parent-secret-text")])
        _write_jsonl(sub, [
            self._human(self.t_act - 20, "sub-secret-text"),
            {"type": "assistant", "timestamp": _iso(self.t_act - 10), "message": {"content": "idsub0001"}},
        ])
        p = self._run()
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn(f"  {sub} L2 {_iso(self.t_act - 10)}", p.stdout)
        self.assertIn(f"  a subagent's record; its session is {parent}", p.stdout)
        self.assertNotIn("messages of a person above it", p.stdout)
        self.assertNotIn("parent-secret-text", p.stdout)
        self.assertNotIn("sub-secret-text", p.stdout)

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    def test_transcript_full_only_named_and_agy_history_check(self):
        _write_jsonl(self.edu, [{"kind": "attempt", "attemptId": "idfull001", "tool": "lms_write", "state": "persisted", "at": _iso(self.t_act)}])
        cid = "conv-1234"
        logs = self.brain / cid / ".system_generated" / "logs"
        _write_jsonl(logs / "transcript.jsonl", [
            {"type": "USER_INPUT", "created_at": _iso(self.t_act - 20), "content": "other line"},
        ])
        _write_jsonl(logs / "transcript_full.jsonl", [
            {"type": "USER_INPUT", "created_at": _iso(self.t_act - 30), "source": "USER_EXPLICIT", "content": "<USER_REQUEST>\nsecret-agy-words\n</USER_REQUEST>\n<ADDITIONAL_METADATA>x</ADDITIONAL_METADATA>"},
            {"type": "GENERIC", "created_at": _iso(self.t_act - 10), "content": "saw idfull001 here"},
        ])
        # First without history.jsonl -> messages of a person not checked.
        p1 = self._run()
        self.assertEqual(p1.returncode, 0, p1.stderr)
        self.assertIn(f"  {logs / 'transcript_full.jsonl'} L2 {_iso(self.t_act - 10)}", p1.stdout)
        self.assertIn("  messages of a person not checked", p1.stdout)
        self.assertNotIn("no message of a person found", p1.stdout)

        # With matching history.jsonl -> reports L1 verified.
        hist = self.agy / ".gemini" / "antigravity-cli" / "history.jsonl"
        _write_jsonl(hist, [{"conversationId": cid, "display": "secret-agy-words", "timestamp": int((self.t_act - 25) * 1000)}])
        p2 = self._run()
        self.assertEqual(p2.returncode, 0, p2.stderr)
        self.assertIn(f"  messages of a person above it in that file: L1 {_iso(self.t_act - 30)}", p2.stdout)
        self.assertNotIn("secret-agy-words", p2.stdout)

    # spec: specs/ap/effect-trace.md#R4
    def test_two_sessions_more_than_five_places_and_older_than_act(self):
        _write_jsonl(self.phone, [
            {"kind": "sms", "id": "idmany001", "op": "result", "sent": True, "t": _iso(self.t_act)},
        ])
        s1 = self.claude / "projC" / "sess-a.jsonl"
        s2 = self.claude / "projC" / "sess-b.jsonl"
        old_ts = self.t_act - 3 * 86400  # 3 days older than the act (still shown!).
        _write_jsonl(s1, [
            {"type": "assistant", "timestamp": _iso(old_ts), "message": {"content": "idmany001"}},
            {"type": "assistant", "timestamp": _iso(old_ts + 10), "message": {"content": "idmany001"}},
            {"type": "assistant", "timestamp": _iso(old_ts + 20), "message": {"content": "idmany001"}},
            {"type": "assistant", "timestamp": _iso(old_ts + 30), "message": {"content": "idmany001"}},
        ])
        _write_jsonl(s2, [
            {"type": "assistant", "timestamp": _iso(old_ts + 5), "message": {"content": "idmany001"}},
            {"type": "assistant", "timestamp": _iso(old_ts + 40), "message": {"content": "idmany001"}},
            {"type": "assistant", "timestamp": _iso(old_ts + 50), "message": {"content": "idmany001"}},
            "not-json idmany001",
        ])
        p = self._run()
        self.assertEqual(p.returncode, 0, p.stderr)
        lines = p.stdout.splitlines()
        # Earliest 5 sorted by time across both files: s1:L1, s2:L1, s1:L2, s1:L3, s1:L4.
        self.assertIn(f"  {s1} L1 {_iso(old_ts)}", lines)
        self.assertIn(f"  {s2} L1 {_iso(old_ts + 5)}", lines)
        self.assertLess(lines.index(f"  {s1} L1 {_iso(old_ts)}"), lines.index(f"  {s2} L1 {_iso(old_ts + 5)}"))
        self.assertIn("  and 3 more places in 1 files", lines)
        self.assertIn("  no message of a person found above it in that file", lines)

        # Also verify malformed-JSON-only hit reports unknown-time and exact token boundary ignores superstrings.
        _write_jsonl(self.phone, [{"kind": "sms", "id": "idtok0001", "op": "result", "sent": True, "t": _iso(self.t_act)}])
        s3 = self.claude / "projC" / "sess-c.jsonl"
        _write_jsonl(s3, [
            {"type": "assistant", "timestamp": _iso(self.t_act - 5), "message": {"content": "xidtok0001y"}},
            "raw broken idtok0001 line",
        ])
        p2 = self._run()
        self.assertIn(f"  {s3} L2 unknown-time", p2.stdout)
        self.assertNotIn("L1 ", p2.stdout)

    # spec: specs/ap/effect-trace.md#R4
    def test_id_after_json_escapes(self):
        _write_jsonl(self.phone, [
            {"kind": "sms", "id": "phsent001", "op": "result", "sent": True, "t": _iso(self.t_act)},
            {"kind": "sms", "id": "phord0001", "op": "result", "sent": True, "t": _iso(self.t_act + 1)},
            {"kind": "sms", "id": "phnest001", "op": "result", "sent": True, "t": _iso(self.t_act + 2)},
            {"kind": "sms", "id": "phtab0001", "op": "result", "sent": True, "t": _iso(self.t_act + 3)},
            {"kind": "sms", "id": "phsup0001", "op": "result", "sent": True, "t": _iso(self.t_act + 4)},
        ])
        sfile = self.claude / "projH" / "sess-esc.jsonl"
        _write_jsonl(sfile, [
            {"type": "user", "timestamp": _iso(self.t_act - 20), "message": {"content": [{"type": "tool_result", "content": "sent\nphsent001"}]}},
            {"type": "user", "timestamp": _iso(self.t_act - 15), "message": {"content": [{"type": "tool_result", "content": "first\nphord0001"}]}},
            {"type": "assistant", "timestamp": _iso(self.t_act - 10), "message": {"content": [{"type": "tool_use", "name": "send", "input": {"id": "phord0001"}}]}},
            {"type": "user", "timestamp": _iso(self.t_act - 8), "message": {"content": [{"type": "tool_result", "content": r"sent\\nphnest001"}]}},
            {"type": "user", "timestamp": _iso(self.t_act - 6), "message": {"content": [{"type": "tool_result", "content": "sent\tphtab0001"}]}},
            {"type": "user", "timestamp": _iso(self.t_act - 4), "message": {"content": [{"type": "tool_result", "content": "sent\nphsup0001x"}]}},
        ])
        p = self._run("--json")
        self.assertEqual(p.returncode, 0, p.stderr)
        by_id = {a["id"]: a for a in json.loads(p.stdout)["acts"]}
        # Tool result "sent\nphsent001" as the only place.
        self.assertEqual([(pl["line"], pl["time"]) for pl in by_id["phsent001"]["places"]], [(1, _iso(self.t_act - 20))])
        # First place after \n and later one after a quote gives the first.
        self.assertEqual(by_id["phord0001"]["places"][0]["line"], 2)
        self.assertEqual(by_id["phord0001"]["places"][1]["line"], 3)
        # Nested escape (\\n -> \\\\n on disk).
        self.assertEqual([(pl["line"], pl["time"]) for pl in by_id["phnest001"]["places"]], [(4, _iso(self.t_act - 8))])
        # Tab escape (\t).
        self.assertEqual([(pl["line"], pl["time"]) for pl in by_id["phtab0001"]["places"]], [(5, _iso(self.t_act - 6))])
        # Longer word after \n still does not match as the id.
        self.assertEqual(by_id["phsup0001"]["places"], [])

    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R6
    def test_not_found_missing_id_and_closing_lines(self):
        _write_jsonl(self.phone, [
            {"kind": "sms", "id": "idmiss001", "op": "result", "sent": True, "t": _iso(self.t_act)},
            {"kind": "sms", "op": "result", "sent": True, "t": _iso(self.t_act - 1)},
        ])
        _write_jsonl(self.claude / "projD" / "sess-d.jsonl", [{"type": "assistant", "timestamp": _iso(self.t_act), "message": {"content": "nothing here"}}])
        p = self._run()
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertIn("  not found in the 1 records searched", p.stdout)
        self.assertIn("  the ledger holds no id", p.stdout)
        self.assertIn("searched: 1 file(s) changed since ", p.stdout)
        self.assertIn(str(self.claude), p.stdout)
        self.assertIn("PC and the phone", p.stdout)

    # spec: specs/ap/effect-trace.md#R3
    def test_grep_failure_never_reports_not_found_and_exits_3(self):
        _write_jsonl(self.phone, [{"kind": "sms", "id": "idgrep001", "op": "result", "sent": True, "t": _iso(self.t_act)}])
        _write_jsonl(self.claude / "projE" / "sess-e.jsonl", [{"type": "assistant", "timestamp": _iso(self.t_act), "message": {"content": "idgrep001"}}])
        fake_bin = self.root / "bin"
        fake_bin.mkdir()
        fake_grep = fake_bin / "grep"
        fake_grep.write_text("#!/bin/sh\nexit 2\n", encoding="utf-8")
        fake_grep.chmod(stat.S_IRWXU)
        env = {**os.environ, "PATH": f"{fake_bin}:{os.environ.get('PATH', '')}"}
        p = self._run(env=env)
        self.assertEqual(p.returncode, 3)
        self.assertNotIn("not found in the", p.stdout)
        self.assertIn("stopped after 0 of 1 files (grep_failed)", p.stdout)

    # spec: specs/ap/effect-trace.md#R6
    def test_time_limit_reports_stopped_after_n_of_m_files_and_exits_3(self):
        _write_jsonl(self.phone, [{"kind": "sms", "id": "idtime001", "op": "result", "sent": True, "t": _iso(self.t_act)}])
        _write_jsonl(self.claude / "projF" / "sess-f.jsonl", [{"type": "assistant", "timestamp": _iso(self.t_act), "message": {"content": "idtime001"}}])
        fake_bin = self.root / "bin-slow"
        fake_bin.mkdir()
        fake_grep = fake_bin / "grep"
        fake_grep.write_text("#!/bin/sh\nsleep 2\nexit 1\n", encoding="utf-8")
        fake_grep.chmod(stat.S_IRWXU)
        env = {**os.environ, "PATH": f"{fake_bin}:{os.environ.get('PATH', '')}"}
        p = self._run("--max-seconds", "0.15", env=env)
        self.assertEqual(p.returncode, 3)
        self.assertIn("stopped after 0 of 1 files (time_limit)", p.stdout)
        self.assertNotIn("not found in the", p.stdout)

    # spec: specs/ap/effect-trace.md#R3
    def test_rejected_id_is_never_printed_raw_and_leading_dash_works(self):
        raw_bad = "BAD SECRET!@#"
        dash_id = "-dash0001"
        _write_jsonl(self.phone, [
            {"kind": "sms", "id": raw_bad, "op": "result", "sent": True, "t": _iso(self.t_act)},
            {"kind": "sms", "id": dash_id, "op": "result", "sent": True, "t": _iso(self.t_act + 1)},
        ])
        _write_jsonl(self.claude / "projG" / "sess-g.jsonl", [
            {"type": "assistant", "timestamp": _iso(self.t_act), "message": {"content": f"has {dash_id}"}},
        ])
        p_txt = self._run()
        self.assertEqual(p_txt.returncode, 0, p_txt.stderr)
        self.assertNotIn(raw_bad, p_txt.stdout)
        self.assertNotIn(raw_bad, p_txt.stderr)
        self.assertIn("invalid", p_txt.stdout)
        self.assertIn(dash_id, p_txt.stdout)

        p_json = self._run("--json")
        self.assertEqual(p_json.returncode, 0, p_json.stderr)
        self.assertNotIn(raw_bad, p_json.stdout)
        self.assertNotIn(raw_bad, p_json.stderr)

    # spec: specs/ap/effect-trace.md#R6
    def test_rejects_removed_flags_and_bad_since(self):
        for flag in ("--content", "--to", "--channel", "--session"):
            p = self._run(flag)
            self.assertEqual(p.returncode, 2, flag)
        p_bad = self._run("--since", "yesterday-ish")
        self.assertEqual(p_bad.returncode, 2)


if __name__ == "__main__":
    unittest.main()
