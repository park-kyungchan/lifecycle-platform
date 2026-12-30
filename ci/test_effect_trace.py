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
        self.assertRegex(by_id[sms_id]["to_hmac"], r"^[0-9a-f]{64}$")
        self.assertTrue(any("PC" in line for line in data["cannot_see"]))
        self.assertTrue(any("root" in line for line in data["cannot_see"]))
        self.assertTrue(any("line-ctl send" in line and "phone-approve" in line for line in data["cannot_see"]))

        # Default text output: <= 4 lines per effect, 12-hex digest, reason label, and no PII.
        txt_res = self._run()
        self.assertEqual(txt_res.returncode, 0, txt_res.stderr)
        for leaked in (INVENTED_PHONE, INVENTED_PHONE_DIGITS, INVENTED_NAME, INVENTED_LINE_ID, INVENTED_TEXT, INVENTED_PUPIL, "FakeOwner"):
            self.assertNotIn(leaked, txt_res.stdout)
        self.assertIn("no session found", txt_res.stdout)
        self.assertIn("receiver named by the owner (number or address): yes", txt_res.stdout)
        self.assertIn("receiver named by the owner (number or address): no", txt_res.stdout)
        self.assertNotIn("receiver named by the owner:", txt_res.stdout)
        self.assertRegex(txt_res.stdout, r"to=hmac-sha256:[0-9a-f]{12}(?:\s|$)")
        self.assertNotRegex(txt_res.stdout, r"to=hmac-sha256:[0-9a-f]{13}")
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
    def test_line_live_wal_shm_no_wal_and_wal_without_shm(self):
        self.phone_journal.unlink(missing_ok=True)
        self.edu_attempts.unlink(missing_ok=True)
        conn = self._make_line_db([("44444444-5555-6666-7777-888888888888", INVENTED_LINE_ID, "push", INVENTED_TEXT, 1798449500000, "sent")], keep_wal=True)
        try:
            # 1) Live -wal and -shm: mode=ro reads newest uncheckpointed row with no warning and writes nothing.
            before = snapshot_tree(self.root)
            res = self._run("--json")
            after = snapshot_tree(self.root)
            # Snapshot db + -wal (no -shm) for case 3 before closing writer.
            no_shm_db = self.root / "line" / "no-shm.sqlite"
            no_shm_db.write_bytes(self.line_db.read_bytes())
            Path(str(no_shm_db) + "-wal").write_bytes(Path(str(self.line_db) + "-wal").read_bytes())
        finally:
            conn.close()
        self.assertEqual(res.returncode, 0, res.stderr)
        # SQLite mode=ro creates no new file and leaves .sqlite and -wal untouched;
        # a separate reader process updates only the WAL read-mark inside existing -shm (same size/mode).
        shm_key = "line/queue.sqlite-shm"
        self.assertEqual(set(before), set(after))
        self.assertEqual({k: v for k, v in before.items() if k != shm_key}, {k: v for k, v in after.items() if k != shm_key})
        self.assertEqual((before[shm_key][0], before[shm_key][2]), (after[shm_key][0], after[shm_key][2]))
        data = json.loads(res.stdout)
        self.assertTrue(any("phone-journal" in u for u in data["unavailable"]))
        self.assertTrue(any("edu-attempts" in u for u in data["unavailable"]))
        self.assertFalse(any("-wal" in u for u in data["unavailable"]))
        self.assertEqual(
            {e["id"] for e in data["effects"]},
            {"44444444-5555-6666-7777-888888888888", "11111111-2222-3333-4444-555555555599"},
        )

        # 2) No -wal (clean close): immutable=1 reads all rows with no warning and writes nothing.
        self.assertFalse(Path(str(self.line_db) + "-wal").exists())
        before = snapshot_tree(self.root)
        res2 = self._run("--json")
        after = snapshot_tree(self.root)
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertEqual(before, after)
        data2 = json.loads(res2.stdout)
        self.assertFalse(any("-wal" in u for u in data2["unavailable"]))
        self.assertEqual(len(data2["effects"]), 2)

        # 3) -wal without -shm: immutable=1 warns and creates no -shm file.
        before = snapshot_tree(self.root)
        res3 = subprocess.run([
            sys.executable, "-I", "-B", str(SCRIPT),
            "--since", "2026-12-28T00:00:00Z",
            "--phone-journal", str(self.phone_journal),
            "--phone-proposals", str(self.phone_proposals),
            "--line-db", str(no_shm_db),
            "--edu-attempts", str(self.edu_attempts),
            "--claude-dir", str(self.claude_dir),
            "--agy-home", str(self.agy_home),
            "--json",
        ], capture_output=True, text=True, check=False)
        after = snapshot_tree(self.root)
        self.assertEqual(res3.returncode, 0, res3.stderr)
        self.assertEqual(before, after)
        self.assertFalse(Path(str(no_shm_db) + "-shm").exists())
        data3 = json.loads(res3.stdout)
        self.assertTrue(any("-wal" in u for u in data3["unavailable"]))
        self.assertEqual([e["id"] for e in data3["effects"]], ["44444444-5555-6666-7777-888888888888"])

    # spec: specs/ap/effect-trace.md#R3
    def test_prescan_skips_unrelated_prioritizes_ledger_and_checks_trunc_and_boundary(self):
        loader = importlib.machinery.SourceFileLoader("ap_effect_trace", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        lid_claude = "f1e2d3c4-1111-2222-3333-444444444444"
        lid_agy = "a1b2c3d4-5555-6666-7777-888888888888"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T12:00:00Z", "op": "result", "id": lid_claude, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T12:00:02Z", "op": "result", "id": lid_agy, "kind": "sms", "ok": True, "sent": True},
        ])
        # Unrelated session + read-only connector session must be skipped.
        p_skip = self.claude_dir / "proj" / "skip.jsonl"
        p_read = self.claude_dir / "proj" / "read-only.jsonl"
        write_jsonl(p_skip, [{"type": "user", "timestamp": "2026-12-28T12:10:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "hello"}}])
        write_jsonl(p_read, [{"type": "assistant", "timestamp": "2026-12-28T12:11:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "r1", "name": "mcp__gmail__get_message", "input": {}}]}}])
        # Newer connector-only session must be scanned AFTER older ledger-id sessions.
        p_conn = self.claude_dir / "proj" / "conn-newer.jsonl"
        write_jsonl(p_conn, [
            {"type": "assistant", "timestamp": "2026-12-28T12:12:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "mcp__gmail__send_message", "input": {"to": INVENTED_EMAIL}}]}},
            {"type": "user", "timestamp": "2026-12-28T12:12:05Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": json.dumps({"ok": True, "messageId": "m1"})}]}},
        ])
        # Ledger id placed strictly across the 1 MiB prescan block boundary (preceded by a space for TOKEN_RE).
        p_bound = self.claude_dir / "proj" / "boundary-id.jsonl"
        row_tpl = {"type": "user", "timestamp": "2026-12-28T12:00:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": ""}]}}
        prefix_len = len(json.dumps(row_tpl).split('""', 1)[0]) + 1
        row_tpl["message"]["content"][0]["content"] = "x" * (mod.PRESCAN_BLOCK - prefix_len - len(lid_claude) // 2 - 1) + " " + lid_claude
        write_jsonl(p_bound, [row_tpl])
        self.assertEqual(p_bound.read_bytes()[mod.PRESCAN_BLOCK - len(lid_claude) // 2:mod.PRESCAN_BLOCK - len(lid_claude) // 2 + len(lid_claude)], lid_claude.encode("utf-8"))
        # Truncated AGY transcript where ledger id lives only in transcript_full.jsonl.
        p_agy = self._make_agy(
            "agy-trunc-id",
            [{"type": "GENERIC", "created_at": "2026-12-28T12:00:02Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"}],
            [],
            full_rows=[{"type": "GENERIC", "created_at": "2026-12-28T12:00:02Z", "step_index": 0, "content": f"id={lid_agy}"}],
        )
        os.utime(p_conn, (1798460000, 1798460000))
        os.utime(p_bound, (1798459500, 1798459500))
        os.utime(p_agy, (1798459400, 1798459400))

        order = []
        orig_cc, orig_agy = mod._scan_claude, mod._scan_agy
        def wrap_cc(path, sid, *a, **kw):
            order.append(sid)
            return orig_cc(path, sid, *a, **kw)
        def wrap_agy(path, cid, *a, **kw):
            order.append(cid)
            return orig_agy(path, cid, *a, **kw)
        mod._scan_claude, mod._scan_agy = wrap_cc, wrap_agy
        from io import StringIO
        buf, old = StringIO(), sys.stdout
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
                "--json",
            ])
        finally:
            sys.stdout = old
        self.assertEqual(rc, 0)
        self.assertEqual(order, ["agy-trunc-id", "boundary-id", "conn-newer"])
        self.assertNotIn("skip", order)
        self.assertNotIn("read-only", order)
        by_id = {e["id"]: e for e in json.loads(buf.getvalue())["effects"]}
        self.assertEqual(by_id[lid_agy]["session"], "agy-trunc-id")
        self.assertEqual(by_id[lid_claude]["session"], "boundary-id")

    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R8
    def test_repl_script_calls_dot_and_bracket_forms(self):
        code = "\n".join([
            "await tools.mcp__gmail__send_message({ to: 'a@example.invalid' });",
            'await tools["mcp__slack__post_message"]({ channel: "C1" });',
            "await tools['mcp__drive__share_file']({ id: '1' });",
            "await tools.mcp__gmail__get_message({ id: '2' });",
            "await run('line-ctl send');",
            "await run('phone-approve');",
        ])
        write_jsonl(self.claude_dir / "proj" / "s-repl.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T15:00:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "run script"}},
            {"type": "assistant", "timestamp": "2026-12-28T15:01:00Z", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tu-repl", "name": "REPL", "input": {"code": code}},
                {"type": "tool_use", "id": "tu-edit", "name": "Edit", "input": {"new_string": "tools.mcp__gmail__send_message({})"}},
            ]}},
            {"type": "user", "timestamp": "2026-12-28T15:01:05Z", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu-repl", "content": "done"},
                {"type": "tool_result", "tool_use_id": "tu-edit", "content": "ok"},
            ]}},
        ])
        # Second REPL call with no tool_result before EOF is still emitted.
        write_jsonl(self.claude_dir / "proj" / "s-repl-abort.jsonl", [
            {"type": "assistant", "timestamp": "2026-12-28T15:02:00Z", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tu-abort", "name": "mcp__bridge__eval", "input": {"script": "tools.mcp__calendar__create_event({})"}},
            ]}},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        data = json.loads(res.stdout)
        got = sorted((e["session"], e["channel"], e["end"], e["raw_state"]) for e in data["effects"])
        self.assertEqual(got, [
            ("s-repl", "mail", "unknown", "called in a script"),
            ("s-repl", "share", "unknown", "called in a script"),
            ("s-repl", "slack", "unknown", "called in a script"),
            ("s-repl-abort", "calendar", "unknown", "called in a script"),
        ])
        self.assertTrue(any("line-ctl send" in s and "phone-approve" in s for s in data["cannot_see"]))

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
        mod.MAX_SECS = mod.MAX_SECS_LONG = -1.0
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

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R8
    def test_timeout_during_prescan_parses_found_and_says_not_searched_to_end(self):
        import time
        from io import StringIO
        loader = importlib.machinery.SourceFileLoader("ap_effect_trace_timeout", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        id_found, id_miss = "cafe0001-1111-2222-3333-444444444444", "cafe0002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:00Z", "op": "result", "id": id_found, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T10:01:00Z", "op": "result", "id": id_miss, "kind": "sms", "ok": True, "sent": True},
        ])
        self._make_agy(
            "agy-hit",
            [{"type": "GENERIC", "created_at": "2026-12-28T10:00:01Z", "step_index": 0, "content": id_found}],
            [],
        )
        p_slow = self.claude_dir / "proj" / "slow-later.jsonl"
        write_jsonl(p_slow, [
            {"type": "user", "timestamp": "2026-12-28T10:01:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": id_miss}]}},
        ])
        p_conn = self.claude_dir / "proj" / "conn-before-stop.jsonl"
        write_jsonl(p_conn, [
            {"type": "assistant", "timestamp": "2026-12-28T09:59:50Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "mcp__gmail__send_message", "input": {"to": INVENTED_EMAIL}}]}},
            {"type": "user", "timestamp": "2026-12-28T10:00:06Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c1", "content": json.dumps({"ok": True, "messageId": "m1"})}]}},
        ])
        os.utime(p_conn, (1798452006, 1798452006))
        os.utime(p_slow, (1798452061, 1798452061))

        orig_prescan = mod._prescan
        def slow_prescan(path, *a, **kw):
            if path.name == "slow-later.jsonl":
                time.sleep(0.15)
                raise mod.BudgetHit("time_limit")
            return orig_prescan(path, *a, **kw)
        mod._prescan = slow_prescan
        mod.PROGRESS_SECS = 0.0

        out, err = StringIO(), StringIO()
        old_out, old_err = sys.stdout, sys.stderr
        sys.stdout, sys.stderr = out, err
        try:
            rc = mod.main([
                "--since", "2026-12-28T00:00:00Z", "--max-seconds", "0.1",
                "--phone-journal", str(self.phone_journal), "--phone-proposals", str(self.phone_proposals),
                "--line-db", str(self.line_db), "--edu-attempts", str(self.edu_attempts),
                "--claude-dir", str(self.claude_dir), "--agy-home", str(self.agy_home),
            ])
        finally:
            sys.stdout, sys.stderr = old_out, old_err
        text = out.getvalue()
        self.assertEqual(rc, 3)
        self.assertIn("agy-hit", text)
        self.assertIn("c1", text)
        self.assertIn("session not searched to the end", text)
        self.assertNotIn("no session found", text)
        self.assertIn("MiB", err.getvalue())
        self.assertEqual(self._run("--max-seconds", "0").returncode, 2)

        # JSON output must not report owner_status=no_session when stopped.
        out_j, err_j = StringIO(), StringIO()
        sys.stdout, sys.stderr = out_j, err_j
        try:
            rc_j = mod.main([
                "--since", "2026-12-28T00:00:00Z", "--max-seconds", "0.1", "--json",
                "--phone-journal", str(self.phone_journal), "--phone-proposals", str(self.phone_proposals),
                "--line-db", str(self.line_db), "--edu-attempts", str(self.edu_attempts),
                "--claude-dir", str(self.claude_dir), "--agy-home", str(self.agy_home),
            ])
        finally:
            sys.stdout, sys.stderr = old_out, old_err
        self.assertEqual(rc_j, 3)
        by_id = {e["id"]: e for e in json.loads(out_j.getvalue())["effects"]}
        self.assertEqual(by_id[id_found]["session"], "agy-hit")
        self.assertEqual(by_id[id_miss]["owner_status"], "session_not_searched_to_end")
        self.assertIn("c1", by_id)
        self.assertEqual(err_j.getvalue(), "")

    # spec: specs/ap/effect-trace.md#R3
    def test_order_agy_first_claude_covering_and_stop_id_search_when_all_found(self):
        from io import StringIO
        loader = importlib.machinery.SourceFileLoader("ap_effect_trace_order", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        lid = "d00d0001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:00Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        p_agy = self._make_agy(
            "agy-small",
            [{"type": "GENERIC", "created_at": "2026-12-28T08:00:00Z", "step_index": 0, "content": "nothing"}],
            [],
        )
        p_fit = self.claude_dir / "proj" / "claude-fits.jsonl"
        write_jsonl(p_fit, [
            {"type": "user", "timestamp": "2026-12-28T09:50:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "start"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:59:55Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "sms"}}]}},
            {"type": "user", "timestamp": "2026-12-28T10:10:00Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": lid}]}},
        ])
        p_after = self.claude_dir / "proj" / "claude-newer-after.jsonl"
        write_jsonl(p_after, [
            {"type": "user", "timestamp": "2026-12-28T10:05:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "later"}},
            {"type": "assistant", "timestamp": "2026-12-28T10:20:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "c2", "name": "mcp__gmail__send_message", "input": {"to": INVENTED_EMAIL}}]}},
        ])
        p_before = self.claude_dir / "proj" / "claude-older-before.jsonl"
        write_jsonl(p_before, [
            {"type": "user", "timestamp": "2026-12-28T08:00:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "early"}},
            {"type": "user", "timestamp": "2026-12-28T08:30:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "done"}},
        ])
        # AGY oldest mtime, claude-newer-after newest mtime, claude-older-before left at current mtime.
        os.utime(p_agy, (1798440000, 1798440000))
        os.utime(p_fit, (1798452600, 1798452600))
        os.utime(p_after, (1798453200, 1798453200))

        seen = []
        orig_prescan = mod._prescan
        def spy_prescan(path, id_re, *a, **kw):
            seen.append((path.stem if path.name != "transcript.jsonl" else path.parts[-4], id_re is not None))
            return orig_prescan(path, id_re, *a, **kw)
        mod._prescan = spy_prescan

        buf, old = StringIO(), sys.stdout
        sys.stdout = buf
        try:
            rc = mod.main([
                "--since", "2026-12-28T00:00:00Z", "--json",
                "--phone-journal", str(self.phone_journal), "--phone-proposals", str(self.phone_proposals),
                "--line-db", str(self.line_db), "--edu-attempts", str(self.edu_attempts),
                "--claude-dir", str(self.claude_dir), "--agy-home", str(self.agy_home),
            ])
        finally:
            sys.stdout = old
        self.assertEqual(rc, 0)
        self.assertEqual(seen, [
            ("agy-small", True),
            ("claude-fits", True),
            ("claude-newer-after", False),
            ("claude-older-before", False),
        ])
        by_id = {e["id"]: e for e in json.loads(buf.getvalue())["effects"]}
        self.assertEqual(by_id[lid]["session"], "claude-fits")

    # spec: specs/ap/effect-trace.md#R3
    def test_reader_after_effect_never_wins_and_earlier_session_wins(self):
        lid = "e0010001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        # AGY reader started a day later and printed the ledger: scanned before Claude.
        p_reader = self._make_agy(
            "agy-reader",
            [
                {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-29T01:00:00Z", "step_index": 0, "content": "audit"},
                {"type": "GENERIC", "created_at": "2026-12-29T01:00:05Z", "step_index": 1, "content": f"journal: {lid}"},
            ],
            [{"conversationId": "agy-reader", "display": "audit", "timestamp": 1798506000000}],
        )
        # Actual caller started before the effect and spans it.
        p_caller = self.claude_dir / "proj" / "claude-caller.jsonl"
        write_jsonl(p_caller, [
            {"type": "user", "timestamp": "2026-12-28T09:10:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "send it"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:16:50Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "p1", "name": "Bash", "input": {"command": "propose"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:16:51Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "p1", "content": lid}]}},
            {"type": "user", "timestamp": "2026-12-28T09:16:55Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "approve"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:17:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "p2", "name": "Bash", "input": {"command": "approve"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:06Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "p2", "content": f"ok {lid}"}]}},
        ])
        os.utime(p_reader, (1798506010, 1798506010))
        os.utime(p_caller, (1798449430, 1798449430))
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        effs = json.loads(res.stdout)["effects"]
        self.assertEqual(len(effs), 1)
        self.assertEqual(effs[0]["runtime"], "claude")
        self.assertEqual(effs[0]["session"], "claude-caller")
        self.assertEqual(effs[0]["readers"], 1)
        # Same session's propose answer and later approval call stay one session and keep the approval's owner lines.
        self.assertEqual([x["line"] for x in effs[0]["owner_lines"]], [1, 4])

    # spec: specs/ap/effect-trace.md#R3
    def test_only_reader_or_stale_hit_reports_no_session_found(self):
        lid_read = "e0020001-1111-2222-3333-444444444444"
        lid_old = "e0020002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid_read, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid_old, "kind": "sms", "ok": True, "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "only-reader.jsonl", [
            {"type": "user", "timestamp": "2026-12-29T02:00:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "read log"}},
            {"type": "assistant", "timestamp": "2026-12-29T02:00:01Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "r1", "name": "Bash", "input": {"command": "cat"}}]}},
            {"type": "user", "timestamp": "2026-12-29T02:00:02Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "r1", "content": lid_read}]}},
            {"type": "assistant", "timestamp": "2026-12-29T02:01:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "r2", "name": "Bash", "input": {"command": "cat"}}]}},
            {"type": "user", "timestamp": "2026-12-29T02:01:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "r2", "content": lid_read}]}},
        ])
        # More than 24 h before the effect: neither session nor reader.
        write_jsonl(self.claude_dir / "proj" / "too-old.jsonl", [
            {"type": "assistant", "timestamp": "2026-12-27T09:16:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "o1", "name": "Bash", "input": {"command": "old"}}]}},
            {"type": "user", "timestamp": "2026-12-27T09:16:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "o1", "content": lid_old}]}},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        by_id = {e["id"]: e for e in json.loads(res.stdout)["effects"]}
        self.assertIsNone(by_id[lid_read]["session"])
        self.assertEqual(by_id[lid_read]["readers"], 1)
        self.assertIsNone(by_id[lid_old]["session"])
        self.assertEqual(by_id[lid_old]["readers"], 0)
        txt = self._run()
        self.assertEqual(txt.returncode, 0, txt.stderr)
        self.assertEqual(txt.stdout.count("who did: no session found"), 2)

    # spec: specs/ap/effect-trace.md#R3
    def test_two_qualifying_sessions_nearer_wins_and_keeps_searching_covering(self):
        from io import StringIO
        loader = importlib.machinery.SourceFileLoader("ap_effect_trace_nearer", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        lid = "e0030001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        # Farther session ends later so _discover ranks it BEFORE the nearer session.
        p_far = self.claude_dir / "proj" / "s-far.jsonl"
        write_jsonl(p_far, [
            {"type": "user", "timestamp": "2026-12-28T09:00:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "far"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:10:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "f1", "name": "Bash", "input": {"command": "x"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:10:01Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "f1", "content": lid}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:10Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "still open"}},
        ])
        p_near = self.claude_dir / "proj" / "s-near.jsonl"
        write_jsonl(p_near, [
            {"type": "user", "timestamp": "2026-12-28T09:15:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "near"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:16:58Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "n1", "name": "Bash", "input": {"command": "y"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:02Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "n1", "content": lid}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:20Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "done"}},
        ])
        # Non-covering session after the effect must see id_re=None once both covering sessions are checked.
        p_later = self.claude_dir / "proj" / "s-later.jsonl"
        write_jsonl(p_later, [
            {"type": "user", "timestamp": "2026-12-28T09:18:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "later"}},
        ])
        seen = []
        orig_prescan = mod._prescan
        def spy_prescan(path, id_re, *a, **kw):
            seen.append((path.stem, id_re is not None))
            return orig_prescan(path, id_re, *a, **kw)
        mod._prescan = spy_prescan
        buf, old = StringIO(), sys.stdout
        sys.stdout = buf
        try:
            rc = mod.main([
                "--since", "2026-12-28T00:00:00Z", "--json",
                "--phone-journal", str(self.phone_journal), "--phone-proposals", str(self.phone_proposals),
                "--line-db", str(self.line_db), "--edu-attempts", str(self.edu_attempts),
                "--claude-dir", str(self.claude_dir), "--agy-home", str(self.agy_home),
            ])
        finally:
            sys.stdout = old
        self.assertEqual(rc, 0)
        self.assertEqual(seen, [("s-far", True), ("s-near", True), ("s-later", False)])
        eff = json.loads(buf.getvalue())["effects"][0]
        self.assertEqual(eff["session"], "s-near")

    # spec: specs/ap/effect-trace.md#R3
    def test_pre_effect_call_beats_in_grace_post_effect_hit(self):
        lid = "e0040001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        p_grace = self.claude_dir / "proj" / "s-grace.jsonl"
        write_jsonl(p_grace, [
            {"type": "user", "timestamp": "2026-12-28T09:16:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "open"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:17:08Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "g1", "name": "Bash", "input": {"command": "peek"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:09Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "g1", "content": lid}]}},
        ])
        p_before = self.claude_dir / "proj" / "s-before.jsonl"
        write_jsonl(p_before, [
            {"type": "user", "timestamp": "2026-12-28T09:15:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "send"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:16:55Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "b1", "name": "Bash", "input": {"command": "send"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:06Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "b1", "content": lid}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:20Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "done"}},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(json.loads(res.stdout)["effects"][0]["session"], "s-before")

    # spec: specs/ap/effect-trace.md#R3
    def test_early_exiting_sender_beats_covering_grace_reader_and_bad_raw_ts(self):
        lid1 = "e0050001-1111-2222-3333-444444444444"
        lid2 = "e0050002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid1, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid2, "kind": "sms", "ok": True, "sent": True},
        ])
        # Covering monitoring session reads both ids inside CALL_GRACE (09:17:08 > 09:17:05).
        write_jsonl(self.claude_dir / "proj" / "s-monitor.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T09:16:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "watch"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:17:08Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "m1", "name": "Bash", "input": {"command": "tail"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:09Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "m1", "content": f"{lid1} {lid2}"}]}},
            {"type": "user", "timestamp": "2026-12-28T09:17:30Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "ok"}},
        ])
        # Real sender 1 exits at 09:16:51 before eff_ts (bucket 1, after s-monitor).
        write_jsonl(self.claude_dir / "proj" / "s-early-exit.jsonl", [
            {"type": "user", "timestamp": "2026-12-28T09:10:00Z", "origin": {"kind": "human"}, "message": {"role": "user", "content": "send"}},
            {"type": "assistant", "timestamp": "2026-12-28T09:16:50Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "p1", "name": "Bash", "input": {"command": "propose"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:16:51Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "p1", "content": lid1}]}},
        ])
        # Real sender 2 has a >64 KiB first line embedding a quoted future timestamp inside payload.
        write_jsonl(self.claude_dir / "proj" / "s-quoted-ts.jsonl", [
            {"type": "user", "message": {"role": "user", "content": '"timestamp":"2099-01-01T00:00:00Z" ' + ("x" * 70000)}},
            {"type": "assistant", "timestamp": "2026-12-28T09:16:50Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "p2", "name": "Bash", "input": {"command": "propose"}}]}},
            {"type": "user", "timestamp": "2026-12-28T09:16:51Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "p2", "content": lid2}]}},
        ])
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        by_id = {e["id"]: e for e in json.loads(res.stdout)["effects"]}
        self.assertEqual(by_id[lid1]["session"], "s-early-exit")
        self.assertEqual(by_id[lid2]["session"], "s-quoted-ts")

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    def test_agy_call_timestamp_non_connector_fifo_and_connector_regex(self):
        lid = "e0060001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:08Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        # AGY call starts at 10:00:05Z (before eff_ts=10:00:08Z), response lands at 10:00:25Z (> CALL_GRACE).
        # Owner sends a second message at 10:00:10Z (after call started, before response arrived).
        hist_rows = [
            {"conversationId": "agy-ts", "display": "first order", "timestamp": 1798452000000},
            {"conversationId": "agy-ts", "display": "after call", "timestamp": 1798452010000},
            {"conversationId": "agy-fifo", "display": "send mail", "timestamp": 1798452100000},
        ]
        log_dir1 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-ts" / ".system_generated" / "logs"
        write_jsonl(log_dir1 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "content": "first order"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:00:05Z", "step_index": 1, "tool_calls": [
                {"name": "run_command", "args": {"cmd": "send"}},
            ]},
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:10Z", "step_index": 2, "content": "after call"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:25Z", "step_index": 3, "content": f"id={lid}"},
        ])
        # Non-connector tool runs before sending connector; unrelated success must not mark send as sent.
        log_dir2 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-fifo" / ".system_generated" / "logs"
        write_jsonl(log_dir2 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:01:40Z", "step_index": 0, "content": "send mail"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:01:45Z", "step_index": 1, "tool_calls": [
                {"name": "read_file", "args": {"path": "x"}},
                {"name": "mcp__gmail__send_message", "args": {"to": INVENTED_EMAIL}},
                {"name": "mcp__other__send_email", "args": {"to": INVENTED_EMAIL}},
                {"name": "mcp__gmail__send_draft", "args": {"id": "d1"}},
                {"name": "mcp__gmail__create_draft", "args": {"to": INVENTED_EMAIL}},
            ]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:46Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "unrelated"})},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:47Z", "step_index": 3, "content": json.dumps({"ok": False, "error": "boom"})},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:48Z", "step_index": 4, "is_error": True, "content": "sent"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:49Z", "step_index": 5, "content": json.dumps({"ok": True, "messageId": "m2"})},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:50Z", "step_index": 6, "content": json.dumps({"ok": True, "messageId": "draft"})},
        ])
        # Truncated AGY USER_INPUT where transcript.jsonl has isMeta=True but transcript_full.jsonl has real user line.
        log_dir3 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-meta" / ".system_generated" / "logs"
        write_jsonl(log_dir3 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "isMeta": True, "created_at": "2026-12-28T10:02:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:02:05Z", "step_index": 1, "tool_calls": [
                {"name": "mcp__gmail__send_message", "args": {"to": INVENTED_EMAIL}},
            ]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:02:06Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m3"})},
        ])
        write_jsonl(log_dir3 / "transcript_full.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:02:00Z", "step_index": 0, "content": "resolved"},
        ])
        hist_rows.append({"conversationId": "agy-meta", "display": "resolved", "timestamp": 1798452120000})
        write_jsonl(self.agy_home / ".gemini" / "antigravity-cli" / "history.jsonl", hist_rows)

        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        effs = json.loads(res.stdout)["effects"]
        by_id = {(e["session"], e["id"]): e for e in effs}
        self.assertEqual(by_id[("agy-ts", lid)]["runtime"], "agy")
        self.assertEqual([x["line"] for x in by_id[("agy-ts", lid)]["owner_lines"]], [1])
        # fifo session: 3 sending connectors (send_message, send_email, send_draft); create_draft excluded.
        fifo_conns = [e for e in effs if e["session"] == "agy-fifo"]
        self.assertEqual(len(fifo_conns), 3)
        self.assertEqual(
            sorted((e["end"], e["raw_state"]) for e in fifo_conns),
            [("not_sent", "tool_err"), ("not_sent", "tool_err"), ("sent", "tool_ok")],
        )
        # agy-meta resolves USER_INPUT from transcript_full.jsonl before checking isMeta.
        self.assertEqual(by_id[("agy-meta", "L2")]["owner_status"], "found")

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    # spec: specs/ap/effect-trace.md#R5
    def test_schema_drift_corrupt_lines_missing_sidecars_and_symlink_reported(self):
        # 1) LINE DB without state column + non-numeric sent_at.
        conn = sqlite3.connect(str(self.line_db))
        conn.execute("CREATE TABLE outbound_messages (send_id TEXT, source_id TEXT, text_preview TEXT, sent_at)")
        conn.executemany(
            "INSERT INTO outbound_messages VALUES (?, ?, ?, ?)",
            [
                ("line-no-state", INVENTED_LINE_ID, "hi", 1798449500000),
                ("line-bad-ts", INVENTED_LINE_ID, "hi", "not-a-number"),
            ],
        )
        conn.commit()
        conn.close()
        # 2) edu-attempts with unknown state must report unknown, never not_sent.
        edu_id = "e0070001-1111-2222-3333-444444444444"
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": edu_id, "tool": "academy_alimtalk", "state": "mystery", "at": "2026-12-28T10:00:00Z"},
        ])
        # 3) phone-proposals is non-dict JSON; phone-journal is a symlink (rejected by O_NOFOLLOW).
        self.phone_proposals.write_text("[]", encoding="utf-8")
        real_j = self.root / "phone" / "real-log.jsonl"
        write_jsonl(real_j, [{"t": "2026-12-28T10:00:00Z", "op": "result", "id": "sym1", "kind": "sms", "ok": True, "sent": True}])
        self.phone_journal.symlink_to(real_j)
        # 4) AGY session without history.jsonl + missing transcript_full.jsonl.
        log_dir = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-miss" / ".system_generated" / "logs"
        write_jsonl(log_dir / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:00:05Z", "step_index": 1, "tool_calls": [
                {"name": "mcp__gmail__send_message", "args": {"to": INVENTED_EMAIL}},
            ]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:06Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m1"})},
        ])
        # 5) Claude session with a malformed JSON line.
        cc_path = self.claude_dir / "proj" / "s-corrupt.jsonl"
        cc_path.parent.mkdir(parents=True, exist_ok=True)
        cc_path.write_text(
            "{not json\n" + json.dumps({"type": "assistant", "timestamp": "2026-12-28T10:05:00Z", "message": {"role": "assistant", "content": [{"type": "tool_use", "id": "c1", "name": "mcp__gmail__send_message", "input": {"to": INVENTED_EMAIL}}]}}) + "\n",
            encoding="utf-8",
        )

        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        data = json.loads(res.stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual(by_id["line-no-state"]["end"], "unknown")
        self.assertNotIn("line-bad-ts", by_id)
        self.assertEqual(by_id[edu_id]["end"], "unknown")
        self.assertEqual(by_id[edu_id]["raw_state"], "unknown_state")
        self.assertNotIn("sym1", by_id)
        unavail = "\n".join(data["unavailable"])
        self.assertIn("state column missing", unavail)
        self.assertIn("non-numeric sent_at", unavail)
        self.assertIn("phone-proposals: expected JSON object", unavail)
        self.assertIn("phone-journal: unreadable", unavail)
        self.assertIn("agy-history: absent", unavail)
        self.assertIn("agy-full:agy-miss: absent", unavail)
        self.assertIn("claude:s-corrupt: 1 malformed JSON line(s) skipped", unavail)

    # spec: specs/ap/effect-trace.md#R2
    def test_malformed_jsonl_line_in_phone_journal_reported(self):
        self.phone_journal.write_text(
            "{broken\n" + json.dumps({"t": "2026-12-28T10:00:00Z", "op": "result", "id": "ok1", "kind": "sms", "ok": True, "sent": True}) + "\n",
            encoding="utf-8",
        )
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        data = json.loads(res.stdout)
        self.assertEqual([e["id"] for e in data["effects"]], ["ok1"])
        self.assertTrue(any("phone-journal: 1 malformed JSON line(s) skipped" in u for u in data["unavailable"]))


if __name__ == "__main__":
    unittest.main()
