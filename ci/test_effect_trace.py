"""Tests of scripts/ap-effect-trace using only invented ledgers and session records."""
import importlib.machinery
import importlib.util
import json
import os
import pty
import select
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-effect-trace"

INVENTED_PHONE = "010-0000-0123"
INVENTED_PHONE_DIGITS = "01000000123"
INVENTED_NAME = "FakePerson Alpha"
INVENTED_LINE_ID = "Udeadbeef000000000000000000000001"
INVENTED_EMAIL = "fake.alpha@example.invalid"
INVENTED_TEXT = "Synthetic secret greeting 98765"
INVENTED_PUPIL = "syn-pupil-999"


def snapshot_tree(root):
    snap = {}
    for dirpath, dirnames, filenames in os.walk(root):
        dirnames.sort()
        for name in sorted(filenames):
            p = Path(dirpath) / name
            st = os.lstat(p)
            snap[str(p.relative_to(root))] = (st.st_size, st.st_mtime_ns, st.st_mode)
    return snap


def write_jsonl(path, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    with open(path, "w", encoding="utf-8") as fh:
        for r in rows:
            fh.write(json.dumps(r, ensure_ascii=False) + "\n")


class EffectTraceTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="ap-effect-trace-test-")
        self.root = Path(self.tmp.name)
        self.phone_journal = self.root / "phone" / "approvals-log.jsonl"
        self.phone_proposals = self.root / "phone" / "approvals.json"
        self.line_db = self.root / "line" / "queue.sqlite"
        self.edu_attempts = self.root / "edu" / "attempts.jsonl"
        self.claude_dir = self.root / "claude" / "projects"
        self.agy_home = self.root / "agy-home"
        self.phone_journal.parent.mkdir(parents=True, exist_ok=True)
        self.line_db.parent.mkdir(parents=True, exist_ok=True)
        self.edu_attempts.parent.mkdir(parents=True, exist_ok=True)
        self.claude_dir.mkdir(parents=True, exist_ok=True)
        self.agy_home.mkdir(parents=True, exist_ok=True)

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self, *extra):
        cmd = [
            sys.executable, "-I", "-B", str(SCRIPT),
            "--since", "2026-12-28T00:00:00Z",
            "--phone-journal", str(self.phone_journal),
            "--phone-proposals", str(self.phone_proposals),
            "--line-db", str(self.line_db),
            "--edu-attempts", str(self.edu_attempts),
            "--claude-dir", str(self.claude_dir),
            "--agy-home", str(self.agy_home),
            *extra,
        ]
        return subprocess.run(cmd, capture_output=True, text=True, check=False)

    def _make_line_db(self, rows, keep_wal=False):
        conn = sqlite3.connect(str(self.line_db))
        conn.execute("PRAGMA journal_mode=WAL;")
        conn.execute("""
            CREATE TABLE outbound_messages (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                send_id TEXT,
                source_id TEXT NOT NULL,
                mode TEXT NOT NULL,
                text_preview TEXT NOT NULL,
                media_path TEXT,
                sent_at INTEGER NOT NULL,
                digest TEXT,
                state TEXT NOT NULL DEFAULT 'sent',
                finished_at INTEGER,
                error TEXT
            );
        """)
        conn.executemany(
            "INSERT INTO outbound_messages (send_id, source_id, mode, text_preview, sent_at, state) VALUES (?, ?, ?, ?, ?, ?)",
            rows,
        )
        conn.commit()
        if keep_wal:
            conn.execute("PRAGMA wal_checkpoint(TRUNCATE);")
            conn.execute("PRAGMA wal_autocheckpoint=0;")
            conn.execute(
                "INSERT INTO outbound_messages (send_id, source_id, mode, text_preview, sent_at, state) VALUES (?, ?, ?, ?, ?, ?)",
                ("11111111-2222-3333-4444-555555555599", INVENTED_LINE_ID, "push", INVENTED_TEXT, 1798449600000, "sent"),
            )
            conn.commit()
            return conn
        conn.close()
        return None

    def _make_agy(self, conv_id, lines, hist_rows, full_rows=None):
        log_dir = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / conv_id / ".system_generated" / "logs"
        write_jsonl(log_dir / "transcript.jsonl", lines)
        if full_rows is not None:
            write_jsonl(log_dir / "transcript_full.jsonl", full_rows)
        hist = self.agy_home / ".gemini" / "antigravity-cli" / "history.jsonl"
        write_jsonl(hist, hist_rows)
        return log_dir / "transcript.jsonl"

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    # spec: specs/ap/effect-trace.md#R7
    # spec: specs/ap/effect-trace.md#R8
    def test_exact_join_both_runtimes_redacted_and_readonly(self):
        # Phone SMS proposal + sent result joined to Antigravity session.
        sms_id = "a1b2c3d4"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": sms_id, "kind": "sms", "by": "agent", "digest": "deadbeef1234"},
            {"t": "2026-12-28T09:17:00Z", "op": "decide", "id": sms_id, "kind": "sms", "decision": "approve", "by": "FakeOwner"},
            {"t": "2026-12-28T09:17:01Z", "op": "use", "id": sms_id, "kind": "sms", "uses_left": 0},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INVENTED_PHONE_DIGITS, "name": INVENTED_NAME, "text": INVENTED_TEXT}},
        }), encoding="utf-8")
        # LINE outbound row joined to Claude Code session (exact UUID).
        line_id = "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee"
        self._make_line_db([(line_id, INVENTED_LINE_ID, "push", INVENTED_TEXT, 1798449500000, "sent")])
        # edu-ops attempt joined to nothing (no session).
        edu_id = "99999999-8888-7777-6666-555555555555"
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": edu_id, "tool": "academy_alimtalk", "state": "open", "step": "before_write", "at": "2026-12-28T09:10:00Z", "studentKey": INVENTED_PUPIL},
            {"kind": "attempt", "attemptId": edu_id, "tool": "academy_alimtalk", "state": "persisted", "step": "reconciled", "settledBy": "save", "at": "2026-12-28T09:11:00Z", "studentKey": INVENTED_PUPIL},
        ])
        # Antigravity session with verified USER_INPUT naming INVENTED_PHONE + exact sms_id in GENERIC output.
        agy_cid = "8b93a660-0000-4000-8000-000000000001"
        owner_msg = f"send message to {INVENTED_PHONE}"
        self._make_agy(
            agy_cid,
            [
                {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T09:12:13Z", "step_index": 0,
                 "content": f"<USER_REQUEST>\n{owner_msg}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nx\n</ADDITIONAL_METADATA>"},
                {"type": "GENERIC", "created_at": "2026-12-28T09:16:51Z", "step_index": 1, "content": f"proposed id={sms_id}"},
            ],
            [{"conversationId": agy_cid, "display": owner_msg, "timestamp": 1798449133000}],
        )
        # Claude Code session with human line + tool_result holding exact line_id.
        cc_sid = "11111111-0000-4000-8000-000000000002"
        write_jsonl(self.claude_dir / "proj" / f"{cc_sid}.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T09:14:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": f"reply to {INVENTED_LINE_ID}"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:18:10Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "tu1", "name": "Bash", "input": {"command": "line-ctl send"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:18:21Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu1", "content": json.dumps({"ok": True, "id": line_id})}]}},
        ])
        # Second Claude session closer in time, holding only a longer hex string containing sms_id.
        other_sid = "22222222-0000-4000-8000-000000000003"
        write_jsonl(self.claude_dir / "proj" / f"{other_sid}.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T09:16:40Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "unrelated"}},
            {"type": "user", "timestamp": "2026-12-28T09:16:52Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "tu2", "content": f"sha=0{sms_id}ff"}]}},
        ])

        before = snapshot_tree(self.root)
        res = self._run("--json")
        after = snapshot_tree(self.root)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(before, after, "read-only trace must write nothing and create no WAL/SHM/lock file")

        # No invented PII or secret text anywhere in default JSON output.
        for leaked in (INVENTED_PHONE, INVENTED_PHONE_DIGITS, INVENTED_NAME, INVENTED_LINE_ID, INVENTED_TEXT, INVENTED_PUPIL, "FakeOwner", owner_msg):
            self.assertNotIn(leaked, res.stdout)

        data = json.loads(res.stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual(by_id[sms_id]["runtime"], "agy")
        self.assertEqual(by_id[sms_id]["session"], agy_cid)
        self.assertEqual(by_id[sms_id]["end"], "sent")
        self.assertEqual(by_id[sms_id]["receiver_named_by_owner"], "yes")
        self.assertEqual(by_id[line_id]["runtime"], "claude")
        self.assertEqual(by_id[line_id]["session"], cc_sid)
        self.assertEqual(by_id[line_id]["end"], "sent")
        self.assertEqual(by_id[line_id]["receiver_named_by_owner"], "yes")
        self.assertIsNone(by_id[edu_id]["session"])
        self.assertEqual(by_id[edu_id]["channel"], "alimtalk")
        self.assertEqual(by_id[edu_id]["end"], "sent")
        self.assertTrue(any("PC" in line for line in data["cannot_see"]))
        self.assertTrue(any("root" in line for line in data["cannot_see"]))

        # Default text output: <= 4 lines per effect and no PII.
        txt_res = self._run()
        self.assertEqual(txt_res.returncode, 0, txt_res.stderr)
        for leaked in (INVENTED_PHONE, INVENTED_PHONE_DIGITS, INVENTED_NAME, INVENTED_LINE_ID, INVENTED_TEXT, INVENTED_PUPIL, "FakeOwner"):
            self.assertNotIn(leaked, txt_res.stdout)
        self.assertIn("no session found", txt_res.stdout)
        effect_lines = [ln for ln in txt_res.stdout.splitlines() if ln.startswith(("who wanted:", "who did:", "what:", "end:"))]
        self.assertEqual(len(effect_lines), 12)  # 3 effects * 4 lines

    # spec: specs/ap/effect-trace.md#R2
    # spec: specs/ap/effect-trace.md#R7
    def test_refused_and_unknown_never_overridden_by_agent_text(self):
        ref_id = "beef0001"
        unk_id = "beef0002"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:00Z", "op": "propose", "id": ref_id, "kind": "sms", "by": "a", "digest": "1"},
            {"t": "2026-12-28T10:00:05Z", "op": "decide", "id": ref_id, "kind": "sms", "decision": "reject", "by": "u"},
            {"t": "2026-12-28T10:01:00Z", "op": "propose", "id": unk_id, "kind": "kakao", "by": "a", "digest": "2"},
            {"t": "2026-12-28T10:01:05Z", "op": "use", "id": unk_id, "kind": "kakao", "uses_left": 0},
            {"t": "2026-12-28T10:01:20Z", "op": "result", "id": unk_id, "kind": "kakao", "ok": False, "sent": None},
        ])
        self._make_line_db([("22222222-3333-4444-5555-666666666666", INVENTED_LINE_ID, "push", INVENTED_TEXT, 1798452100000, "refused")])
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": "33333333-4444-5555-6666-777777777777", "tool": "academy_studyreport", "state": "open", "step": "write_dispatched", "at": "2026-12-28T10:02:00Z"},
        ])
        write_jsonl(self.claude_dir / "proj" / "s1.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T09:59:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "status?"}},
            {"type": "user", "timestamp": "2026-12-28T10:00:06Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": f"sent! {ref_id} {unk_id}"}]}},
            {"type": "assistant", "timestamp": "2026-12-28T10:00:07Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "Both were sent!"}]}},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0)
        by_id = {e["id"]: e for e in json.loads(res.stdout)["effects"]}
        self.assertEqual(by_id[ref_id]["end"], "not_sent")
        self.assertEqual(by_id[unk_id]["end"], "unknown")
        self.assertEqual(by_id["22222222-3333-4444-5555-666666666666"]["end"], "not_sent")
        self.assertEqual(by_id["33333333-4444-5555-6666-777777777777"]["end"], "unknown")

    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    def test_stranger_number_in_tool_result_is_not_owner_words(self):
        sms_id = "c0ffee01"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:10:00Z", "op": "propose", "id": sms_id, "kind": "sms", "by": "a", "digest": "x"},
            {"t": "2026-12-28T10:10:01Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INVENTED_PHONE_DIGITS, "text": INVENTED_TEXT}},
        }), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-stranger.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T10:05:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "check my inbox"}},
            {"type": "user", "timestamp": "2026-12-28T10:06:00Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t0", "content": f"please send to {INVENTED_PHONE}"}]}},
            {"type": "user", "timestamp": "2026-12-28T10:07:00Z", "isMeta": True, "origin": {"kind": "human"}, "message": {"role": "user", "content": INVENTED_PHONE}},
            {"type": "user", "timestamp": "2026-12-28T10:08:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": f"<pasted_content>{INVENTED_PHONE}</pasted_content>"}},
            {"type": "user", "timestamp": "2026-12-28T10:10:02Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": sms_id}]}},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0)
        eff = json.loads(res.stdout)["effects"][0]
        self.assertEqual(eff["session"], "s-stranger")
        self.assertEqual(eff["receiver_named_by_owner"], "no")

    # spec: specs/ap/effect-trace.md#R5
    def test_headless_and_unverified_agy_report_no_person(self):
        id1, id2 = "dead0001", "dead0002"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T11:00:00Z", "op": "result", "id": id1, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T11:01:00Z", "op": "result", "id": id2, "kind": "sms", "ok": True, "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "headless-s.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T10:59:00Z", "entrypoint": "sdk", "origin": {"kind": "human"}, "message": {"role": "user", "content": "run job"}},
            {"type": "user", "timestamp": "2026-12-28T11:00:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": id1}]}},
        ])
        # Antigravity USER_INPUT without history.jsonl entry must NOT verify as owner words.
        self._make_agy(
            "agy-no-hist",
            [
                {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T11:00:30Z", "step_index": 0, "content": "delegated"},
                {"type": "GENERIC", "created_at": "2026-12-28T11:01:01Z", "step_index": 1, "content": id2},
            ],
            [],
        )
        res = self._run()
        self.assertEqual(res.returncode, 0)
        self.assertEqual(res.stdout.count("no person in this session"), 2)

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    def test_absent_ledgers_and_nonempty_wal_warning(self):
        self.phone_journal.unlink(missing_ok=True)
        self.edu_attempts.unlink(missing_ok=True)
        conn = self._make_line_db([("44444444-5555-6666-7777-888888888888", INVENTED_LINE_ID, "push", INVENTED_TEXT, 1798449500000, "sent")], keep_wal=True)
        try:
            before = snapshot_tree(self.root)
            res = self._run("--json")
            after = snapshot_tree(self.root)
        finally:
            conn.close()
        self.assertEqual(res.returncode, 0)
        self.assertEqual(before, after)
        data = json.loads(res.stdout)
        self.assertTrue(any("phone-journal" in u for u in data["unavailable"]))
        self.assertTrue(any("edu-attempts" in u for u in data["unavailable"]))
        self.assertTrue(any("-wal" in u for u in data["unavailable"]))
        self.assertEqual(len(data["effects"]), 1)

    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R8
    def test_connector_calls_agy_truncated_and_filters(self):
        long_msg = f"please mail {INVENTED_EMAIL}"
        self._make_agy(
            "agy-full",
            [
                {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T12:00:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "please ..."},
                {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T12:01:00Z", "step_index": 1, "tool_calls": [
                    {"name": "mcp__gmail__send_message", "args": {"to": INVENTED_EMAIL, "subject": "hi", "body": INVENTED_TEXT}},
                ]},
                {"type": "GENERIC", "created_at": "2026-12-28T12:01:05Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m1"})},
            ],
            [{"conversationId": "agy-full", "display": long_msg, "timestamp": 1798459200000}],
            full_rows=[
                {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T12:00:00Z", "step_index": 0, "content": long_msg},
            ],
        )
        res = self._run("--channel", "mail", "--to", INVENTED_EMAIL, "--json")
        self.assertEqual(res.returncode, 0)
        self.assertNotIn(INVENTED_EMAIL, res.stdout)
        self.assertNotIn(INVENTED_TEXT, res.stdout)
        effs = json.loads(res.stdout)["effects"]
        self.assertEqual(len(effs), 1)
        self.assertEqual(effs[0]["end"], "sent")
        self.assertEqual(effs[0]["receiver_named_by_owner"], "yes")

    # spec: specs/ap/effect-trace.md#R7
    def test_content_flag_refused_without_tty(self):
        res = self._run("--content")
        self.assertEqual(res.returncode, 2)
        self.assertIn("terminal", res.stderr)

    # spec: specs/ap/effect-trace.md#R7
    def test_content_flag_works_with_tty_and_shows_text(self):
        sms_id = "f00d0001"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:15:00Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INVENTED_PHONE_DIGITS, "text": INVENTED_TEXT}},
        }), encoding="utf-8")
        master, slave = pty.openpty()
        try:
            proc = subprocess.Popen(
                [
                    sys.executable, "-I", "-B", str(SCRIPT),
                    "--since", "2026-12-28T00:00:00Z",
                    "--phone-journal", str(self.phone_journal),
                    "--phone-proposals", str(self.phone_proposals),
                    "--line-db", str(self.line_db),
                    "--edu-attempts", str(self.edu_attempts),
                    "--claude-dir", str(self.claude_dir),
                    "--agy-home", str(self.agy_home),
                    "--content",
                ],
                stdout=slave, stderr=slave, close_fds=True,
            )
            os.close(slave)
            slave = -1
            chunks = []
            while True:
                rlist, _, _ = select.select([master], [], [], 5.0)
                if not rlist:
                    break
                try:
                    data = os.read(master, 4096)
                except OSError:
                    break
                if not data:
                    break
                chunks.append(data)
            rc = proc.wait(timeout=5)
        finally:
            if slave >= 0:
                os.close(slave)
            os.close(master)
        out = b"".join(chunks).decode("utf-8", "replace")
        self.assertEqual(rc, 0, out)
        self.assertIn(INVENTED_PHONE_DIGITS, out)
        self.assertIn(INVENTED_TEXT, out)

    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    def test_claude_queued_prompt_and_owner_lines_capped_at_three(self):
        sms_id = "abcd9999"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T13:10:00Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INVENTED_PHONE_DIGITS, "text": INVENTED_TEXT}},
        }), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-queue.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T13:01:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "msg1"}},
            {"type": "user", "timestamp": "2026-12-28T13:02:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": f"use {INVENTED_PHONE}"}},
            {"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-12-28T13:03:00Z", "content": "<task-notification>skip</task-notification>"},
            {"type": "attachment", "timestamp": "2026-12-28T13:04:00Z", "attachment": {"type": "queued_command", "origin": {"kind": "human"}, "prompt": "queued3"}},
            {"type": "user", "timestamp": "2026-12-28T13:05:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "msg4"}},
            {"type": "user", "timestamp": "2026-12-28T13:10:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": sms_id}]}},
        ])
        res = self._run("--session", "s-queue", "--json")
        self.assertEqual(res.returncode, 0)
        eff = json.loads(res.stdout)["effects"][0]
        self.assertEqual(len(eff["owner_lines"]), 3)
        self.assertEqual([x["line"] for x in eff["owner_lines"]], [2, 4, 5])
        self.assertEqual(eff["receiver_named_by_owner"], "yes")

    # spec: specs/ap/effect-trace.md#R2
    def test_phone_use_without_result_and_edu_abandoned_and_not_found(self):
        use_id = "beef1111"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T14:00:00Z", "op": "propose", "id": use_id, "kind": "sms", "by": "a", "digest": "d"},
            {"t": "2026-12-28T14:00:05Z", "op": "use", "id": use_id, "kind": "sms", "uses_left": 0},
        ])
        ab_id = "aaaaaaaa-1111-2222-3333-444444444444"
        nf_id = "bbbbbbbb-1111-2222-3333-444444444444"
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": ab_id, "tool": "academy_exam_save", "state": "absent", "settledBy": "teacher", "at": "2026-12-28T14:01:00Z"},
            {"kind": "attempt", "attemptId": nf_id, "tool": "academy_exam_assign", "state": "absent", "settledBy": "readback", "at": "2026-12-28T14:02:00Z"},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0)
        by_id = {e["id"]: e for e in json.loads(res.stdout)["effects"]}
        self.assertEqual(by_id[use_id]["end"], "unknown")
        self.assertEqual(by_id[ab_id]["end"], "unknown")
        self.assertEqual(by_id[nf_id]["end"], "not_sent")

    # spec: specs/ap/effect-trace.md#R8
    def test_budget_hit_exits_3(self):
        loader = importlib.machinery.SourceFileLoader("ap_effect_trace", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        write_jsonl(self.claude_dir / "proj" / "s1.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T12:00:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "hi"}},
        ])
        mod.MAX_SECS = -1.0
        old_stdout = sys.stdout
        from io import StringIO
        buf = StringIO()
        sys.stdout = buf
        try:
            rc = mod.main([
                "--since", "2026-12-28T00:00:00Z",
                "--phone-journal", str(self.phone_journal),
                "--phone-proposals", str(self.phone_proposals),
                "--line-db", str(self.line_db),
                "--edu-attempts", str(self.edu_attempts),
                "--claude-dir", str(self.claude_dir),
                "--agy-home", str(self.agy_home),
            ])
        finally:
            sys.stdout = old_stdout
        self.assertEqual(rc, 3)
        self.assertIn("not read", buf.getvalue())


if __name__ == "__main__":
    unittest.main()
