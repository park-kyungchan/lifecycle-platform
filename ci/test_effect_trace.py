"""Tests of scripts/ap-effect-trace using only invented ledgers and session records."""
import importlib.machinery, importlib.util, json, os, pty, select, sqlite3, subprocess, sys, tempfile, unittest
from io import StringIO
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-effect-trace"
INV_PHONE, INV_DIGITS, INV_NAME = "010-0000-0123", "01000000123", "FakePerson Alpha"
INV_LINE, INV_EMAIL = "Udeadbeef000000000000000000000001", "fake.alpha@example.invalid"
INV_TEXT, INV_PUPIL = "Synthetic secret greeting 98765", "syn-pupil-999"


def snapshot_tree(root):
    snap = {}
    for dp, dns, fns in os.walk(root):
        dns.sort()
        for name in sorted(fns):
            p = Path(dp) / name
            st = os.lstat(p)
            snap[str(p.relative_to(root))] = (st.st_size, st.st_mtime_ns, st.st_mode)
    return snap


def write_jsonl(path, rows):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text("".join(json.dumps(r, ensure_ascii=False) + "\n" for r in rows), encoding="utf-8")


def load_mod(name="ap_effect_trace_mod"):
    loader = importlib.machinery.SourceFileLoader(name, str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def cc_human(ts, text, **kw):
    return {"type": "user", "timestamp": ts, "origin": {"kind": "human"}, "message": {"role": "user", "content": text}, **kw}


def cc_use(ts, tuid, name, inp, **kw):
    return {"type": "assistant", "timestamp": ts, "message": {"role": "assistant", "content": [{"type": "tool_use", "id": tuid, "name": name, "input": inp}]}, **kw}


def cc_res(ts, tuid, content, **kw):
    return {"type": "user", "timestamp": ts, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": tuid, "content": content}]}, **kw}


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
        for d in (self.phone_journal.parent, self.line_db.parent, self.edu_attempts.parent, self.claude_dir, self.agy_home):
            d.mkdir(parents=True, exist_ok=True)

    def tearDown(self):
        self.tmp.cleanup()

    def _base_args(self, since="2026-12-28T00:00:00Z", line_db=None):
        return ["--since", since, "--phone-journal", str(self.phone_journal), "--phone-proposals", str(self.phone_proposals),
                "--line-db", str(line_db or self.line_db), "--edu-attempts", str(self.edu_attempts),
                "--claude-dir", str(self.claude_dir), "--agy-home", str(self.agy_home)]

    def _run(self, *extra, since="2026-12-28T00:00:00Z", line_db=None, env=None):
        return subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *self._base_args(since, line_db), *extra],
                              capture_output=True, text=True, check=False, env=env)

    def _run_mod(self, mod, *extra):
        out, err = StringIO(), StringIO()
        old_o, old_e = sys.stdout, sys.stderr
        sys.stdout, sys.stderr = out, err
        try:
            rc = mod.main([*self._base_args(), *extra])
        finally:
            sys.stdout, sys.stderr = old_o, old_e
        return rc, out.getvalue(), err.getvalue()

    def _make_line_db(self, rows, keep_wal=False):
        conn = sqlite3.connect(str(self.line_db))
        conn.execute("PRAGMA journal_mode=WAL;")
        conn.execute("CREATE TABLE outbound_messages (id INTEGER PRIMARY KEY AUTOINCREMENT, send_id TEXT, source_id TEXT NOT NULL, "
                     "mode TEXT NOT NULL, text_preview TEXT NOT NULL, media_path TEXT, sent_at INTEGER NOT NULL, digest TEXT, "
                     "state TEXT NOT NULL DEFAULT 'sent', finished_at INTEGER, error TEXT);")
        conn.executemany("INSERT INTO outbound_messages (send_id, source_id, mode, text_preview, sent_at, state) VALUES (?, ?, ?, ?, ?, ?)", rows)
        conn.commit()
        if keep_wal:
            conn.execute("PRAGMA wal_checkpoint(TRUNCATE);")
            conn.execute("PRAGMA wal_autocheckpoint=0;")
            conn.execute("INSERT INTO outbound_messages (send_id, source_id, mode, text_preview, sent_at, state) VALUES (?, ?, ?, ?, ?, ?)",
                         ("11111111-2222-3333-4444-555555555599", INV_LINE, "push", INV_TEXT, 1798449600000, "sent"))
            conn.commit()
            return conn
        conn.close()
        return None

    def _make_agy(self, cid, lines, hist_rows, full_rows=None):
        ld = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / cid / ".system_generated" / "logs"
        write_jsonl(ld / "transcript.jsonl", lines)
        if full_rows is not None:
            write_jsonl(ld / "transcript_full.jsonl", full_rows)
        write_jsonl(self.agy_home / ".gemini" / "antigravity-cli" / "history.jsonl", hist_rows)
        return ld / "transcript.jsonl"

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    # spec: specs/ap/effect-trace.md#R7
    # spec: specs/ap/effect-trace.md#R8
    def test_exact_join_both_runtimes_redacted_and_readonly(self):
        sms_id, line_id, edu_id = "a1b2c3d4", "aaaaaaaa-bbbb-cccc-dddd-eeeeeeeeeeee", "99999999-8888-7777-6666-555555555555"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": sms_id, "kind": "sms", "by": "agent", "digest": "deadbeef1234"},
            {"t": "2026-12-28T09:17:00Z", "op": "decide", "id": sms_id, "kind": "sms", "decision": "approve", "by": "FakeOwner"},
            {"t": "2026-12-28T09:17:01Z", "op": "use", "id": sms_id, "kind": "sms", "uses_left": 0},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "name": INV_NAME, "text": INV_TEXT}}}), encoding="utf-8")
        self._make_line_db([(line_id, INV_LINE, "push", INV_TEXT, 1798449500000, "sent")])
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": edu_id, "tool": "academy_alimtalk", "state": "open", "step": "before_write", "at": "2026-12-28T09:10:00Z", "studentKey": INV_PUPIL},
            {"kind": "attempt", "attemptId": edu_id, "tool": "academy_alimtalk", "state": "persisted", "step": "reconciled", "settledBy": "save", "at": "2026-12-28T09:11:00Z", "studentKey": INV_PUPIL},
        ])
        agy_cid, owner_msg = "8b93a660-0000-4000-8000-000000000001", f"send message to {INV_PHONE}"
        self._make_agy(agy_cid, [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T09:12:13Z", "step_index": 0,
             "content": f"<USER_REQUEST>\n{owner_msg}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nx\n</ADDITIONAL_METADATA>"},
            {"type": "GENERIC", "created_at": "2026-12-28T09:16:51Z", "step_index": 1, "content": f"proposed id={sms_id}"},
        ], [{"conversationId": agy_cid, "display": owner_msg, "timestamp": 1798449133000}])
        cc_sid = "11111111-0000-4000-8000-000000000002"
        write_jsonl(self.claude_dir / "proj" / f"{cc_sid}.jsonl", [
            cc_human("2026-12-28T09:14:00Z", f"reply to {INV_LINE}"),
            cc_use("2026-12-28T09:18:10Z", "tu1", "Bash", {"command": "line-ctl send"}),
            cc_res("2026-12-28T09:18:21Z", "tu1", json.dumps({"ok": True, "id": line_id})),
        ])
        write_jsonl(self.claude_dir / "proj" / "22222222-0000-4000-8000-000000000003.jsonl", [
            cc_human("2026-12-28T09:16:40Z", "unrelated"),
            cc_res("2026-12-28T09:16:52Z", "tu2", f"sha=0{sms_id}ff"),
        ])
        before = snapshot_tree(self.root)
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(before, snapshot_tree(self.root))
        for leaked in (INV_PHONE, INV_DIGITS, INV_NAME, INV_LINE, INV_TEXT, INV_PUPIL, "FakeOwner", owner_msg):
            self.assertNotIn(leaked, res.stdout)
        data = json.loads(res.stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual((by_id[sms_id]["runtime"], by_id[sms_id]["session"], by_id[sms_id]["end"], by_id[sms_id]["receiver_named_by_owner"]), ("agy", agy_cid, "sent", "yes"))
        self.assertEqual((by_id[line_id]["runtime"], by_id[line_id]["session"], by_id[line_id]["end"], by_id[line_id]["receiver_named_by_owner"]), ("claude", cc_sid, "sent", "yes"))
        self.assertEqual((by_id[edu_id]["session"], by_id[edu_id]["channel"], by_id[edu_id]["end"]), (None, "alimtalk", "sent"))
        self.assertRegex(by_id[sms_id]["to_hmac"], r"^[0-9a-f]{64}$")
        for want in ("PC", "root", "line-ctl send", "symlinked", "Antigravity"):
            self.assertTrue(any(want in line for line in data["cannot_see"]))
        self.assertTrue(any("phone-approve" in line for line in data["cannot_see"]))
        txt = self._run()
        self.assertEqual(txt.returncode, 0, txt.stderr)
        for leaked in (INV_PHONE, INV_DIGITS, INV_NAME, INV_LINE, INV_TEXT, INV_PUPIL, "FakeOwner"):
            self.assertNotIn(leaked, txt.stdout)
        self.assertIn("no session found", txt.stdout)
        self.assertIn("receiver named by the owner (number or address): yes", txt.stdout)
        self.assertIn("receiver named by the owner (number or address): no", txt.stdout)
        self.assertRegex(txt.stdout, r"to=hmac-sha256:[0-9a-f]{12}(?:\s|$)")
        self.assertNotRegex(txt.stdout, r"to=hmac-sha256:[0-9a-f]{13}")
        self.assertEqual(sum(1 for ln in txt.stdout.splitlines() if ln.startswith(("who wanted:", "who did:", "what:", "end:"))), 12)

    # spec: specs/ap/effect-trace.md#R2
    # spec: specs/ap/effect-trace.md#R7
    def test_refused_and_unknown_never_overridden_by_agent_text(self):
        ref_id, unk_id = "beef0001", "beef0002"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:00Z", "op": "propose", "id": ref_id, "kind": "sms", "by": "a", "digest": "1"},
            {"t": "2026-12-28T10:00:05Z", "op": "decide", "id": ref_id, "kind": "sms", "decision": "reject", "by": "u"},
            {"t": "2026-12-28T10:01:00Z", "op": "propose", "id": unk_id, "kind": "kakao", "by": "a", "digest": "2"},
            {"t": "2026-12-28T10:01:05Z", "op": "use", "id": unk_id, "kind": "kakao", "uses_left": 0},
            {"t": "2026-12-28T10:01:20Z", "op": "result", "id": unk_id, "kind": "kakao", "ok": False, "sent": None},
        ])
        self._make_line_db([("22222222-3333-4444-5555-666666666666", INV_LINE, "push", INV_TEXT, 1798452100000, "refused")])
        write_jsonl(self.edu_attempts, [{"kind": "attempt", "attemptId": "33333333-4444-5555-6666-777777777777", "tool": "academy_studyreport", "state": "open", "step": "write_dispatched", "at": "2026-12-28T10:02:00Z"}])
        write_jsonl(self.claude_dir / "proj" / "s1.jsonl", [
            cc_human("2026-12-28T09:59:00Z", "status?"),
            cc_res("2026-12-28T10:00:06Z", "t1", f"sent! {ref_id} {unk_id}"),
            {"type": "assistant", "timestamp": "2026-12-28T10:00:07Z", "message": {"role": "assistant", "content": [{"type": "text", "text": "Both were sent!"}]}},
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[ref_id]["end"], by_id[unk_id]["end"]), ("not_sent", "unknown"))
        self.assertEqual((by_id["22222222-3333-4444-5555-666666666666"]["end"], by_id["33333333-4444-5555-6666-777777777777"]["end"]), ("not_sent", "unknown"))

    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    def test_stranger_number_in_tool_result_is_not_owner_words(self):
        sms_id = "c0ffee01"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:10:00Z", "op": "propose", "id": sms_id, "kind": "sms"},
            {"t": "2026-12-28T10:10:01Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}}), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-stranger.jsonl", [
            cc_human("2026-12-28T10:05:00Z", "check my inbox"),
            cc_res("2026-12-28T10:06:00Z", "t0", f"please send to {INV_PHONE}"),
            cc_human("2026-12-28T10:07:00Z", INV_PHONE, isMeta=True),
            cc_human("2026-12-28T10:08:00Z", f"<pasted_content>{INV_PHONE}</pasted_content>"),
            cc_use("2026-12-28T10:10:00Z", "t1", "Bash", {"command": "send"}),
            cc_res("2026-12-28T10:10:02Z", "t1", sms_id),
        ])
        eff = json.loads(self._run("--json").stdout)["effects"][0]
        self.assertEqual((eff["session"], eff["receiver_named_by_owner"]), ("s-stranger", "no"))

    # spec: specs/ap/effect-trace.md#R5
    def test_headless_and_unverified_agy_report_no_person(self):
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:59:59Z", "op": "propose", "id": "dead0001", "kind": "sms"},
            {"t": "2026-12-28T11:00:00Z", "op": "result", "id": "dead0001", "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T11:00:59Z", "op": "propose", "id": "dead0002", "kind": "sms"},
            {"t": "2026-12-28T11:01:00Z", "op": "result", "id": "dead0002", "kind": "sms", "ok": True, "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "headless-s.jsonl", [
            cc_human("2026-12-28T10:59:00Z", "run job", entrypoint="sdk"),
            cc_use("2026-12-28T10:59:59Z", "t1", "Bash", {"command": "send"}),
            cc_res("2026-12-28T11:00:01Z", "t1", "dead0001"),
        ])
        self._make_agy("agy-no-hist", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T11:00:30Z", "step_index": 0, "content": "delegated"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T11:00:59Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "send"}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T11:01:01Z", "step_index": 2, "content": "dead0002"},
        ], [])
        self.assertEqual(self._run().stdout.count("no person in this session"), 2)

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    def test_line_live_wal_shm_no_wal_and_wal_without_shm(self):
        conn = self._make_line_db([("44444444-5555-6666-7777-888888888888", INV_LINE, "push", INV_TEXT, 1798449500000, "sent")], keep_wal=True)
        try:
            before = snapshot_tree(self.root)
            res = self._run("--json")
            after = snapshot_tree(self.root)
            no_shm_db = self.root / "line" / "no-shm.sqlite"
            no_shm_db.write_bytes(self.line_db.read_bytes())
            Path(str(no_shm_db) + "-wal").write_bytes(Path(str(self.line_db) + "-wal").read_bytes())
        finally:
            conn.close()
        self.assertEqual(res.returncode, 0, res.stderr)
        shm_key = "line/queue.sqlite-shm"
        self.assertEqual(set(before), set(after))
        self.assertEqual({k: v for k, v in before.items() if k != shm_key}, {k: v for k, v in after.items() if k != shm_key})
        self.assertEqual((before[shm_key][0], before[shm_key][2]), (after[shm_key][0], after[shm_key][2]))
        data = json.loads(res.stdout)
        self.assertTrue(any("phone-journal" in u for u in data["unavailable"]))
        self.assertTrue(any("edu-attempts" in u for u in data["unavailable"]))
        self.assertFalse(any("-wal" in u for u in data["unavailable"]))
        self.assertEqual({e["id"] for e in data["effects"]}, {"44444444-5555-6666-7777-888888888888", "11111111-2222-3333-4444-555555555599"})
        before2 = snapshot_tree(self.root)
        res2 = self._run("--json")
        self.assertEqual(res2.returncode, 0, res2.stderr)
        self.assertEqual(before2, snapshot_tree(self.root))
        self.assertEqual(len(json.loads(res2.stdout)["effects"]), 2)
        before3 = snapshot_tree(self.root)
        res3 = self._run("--json", line_db=no_shm_db)
        self.assertEqual(res3.returncode, 0, res3.stderr)
        self.assertEqual(before3, snapshot_tree(self.root))
        self.assertFalse(Path(str(no_shm_db) + "-shm").exists())
        data3 = json.loads(res3.stdout)
        self.assertTrue(any("-wal" in u for u in data3["unavailable"]))
        self.assertEqual([e["id"] for e in data3["effects"]], ["44444444-5555-6666-7777-888888888888"])

    # spec: specs/ap/effect-trace.md#R3
    def test_grep_skips_unrelated_finds_trunc_full_and_skips_bad_ids(self):
        mod = load_mod("ap_effect_trace_grep")
        lid_agy, bad_id = "a1b2c3d4-5555-6666-7777-888888888888", "bad\nid"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T12:00:01Z", "op": "propose", "id": lid_agy, "kind": "sms"},
            {"t": "2026-12-28T12:00:02Z", "op": "result", "id": lid_agy, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T12:00:03Z", "op": "result", "id": bad_id, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T12:00:04Z", "op": "result", "id": "ok1", "kind": "sms", "ok": True, "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "skip.jsonl", [cc_human("2026-12-28T12:10:00Z", "hello")])
        write_jsonl(self.claude_dir / "proj" / "read-only.jsonl", [cc_use("2026-12-28T12:11:00Z", "r1", "mcp__gmail__get_message", {})])
        self._make_agy("agy-trunc-id", [
            {"type": "GENERIC", "created_at": "2026-12-28T12:00:02Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"},
        ], [], full_rows=[{"type": "GENERIC", "created_at": "2026-12-28T12:00:02Z", "step_index": 0, "content": f"id={lid_agy}"}])
        parsed, orig_cc, orig_agy = [], mod._scan_claude, mod._scan_agy
        mod._scan_claude = lambda p, sid, *a, **kw: (parsed.append(sid), orig_cc(p, sid, *a, **kw))[1]
        mod._scan_agy = lambda p, cid, *a, **kw: (parsed.append(cid), orig_agy(p, cid, *a, **kw))[1]
        rc, out, _ = self._run_mod(mod, "--json")
        self.assertEqual(rc, 0)
        self.assertNotIn("skip", parsed)
        self.assertEqual(parsed.count("agy-trunc-id"), 1)
        data = json.loads(out)
        self.assertEqual({e["id"]: e for e in data["effects"]}[lid_agy]["session"], "agy-trunc-id")
        self.assertTrue(any("ledger-id: 2 id(s) skipped" in u for u in data["unavailable"]))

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
            cc_human("2026-12-28T15:00:00Z", "run script"),
            {"type": "assistant", "timestamp": "2026-12-28T15:01:00Z", "message": {"role": "assistant", "content": [
                {"type": "tool_use", "id": "tu-repl", "name": "REPL", "input": {"code": code}},
                {"type": "tool_use", "id": "tu-edit", "name": "Edit", "input": {"new_string": "tools.mcp__gmail__send_message({})"}},
            ]}},
            {"type": "user", "timestamp": "2026-12-28T15:01:05Z", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu-repl", "content": "done"},
                {"type": "tool_result", "tool_use_id": "tu-edit", "content": "ok"},
            ]}},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-repl-abort.jsonl", [
            cc_use("2026-12-28T15:02:00Z", "tu-abort", "mcp__bridge__eval", {"script": "tools.mcp__calendar__create_event({})"}),
        ])
        data = json.loads(self._run("--json").stdout)
        got = sorted((e["session"], e["channel"], e["end"], e["raw_state"]) for e in data["effects"])
        self.assertEqual(got, [
            ("s-repl", "mail", "unknown", "called in a script"),
            ("s-repl", "share", "unknown", "called in a script"),
            ("s-repl", "slack", "unknown", "called in a script"),
            ("s-repl-abort", "calendar", "unknown", "called in a script"),
        ])

    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R8
    def test_connector_calls_agy_truncated_and_filters(self):
        long_msg = f"please mail {INV_EMAIL}"
        self._make_agy("agy-full", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T12:00:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "please ..."},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T12:01:00Z", "step_index": 1, "tool_calls": [
                {"name": "mcp__gmail__send_message", "args": {"to": INV_EMAIL, "subject": "hi", "body": INV_TEXT}},
            ]},
            {"type": "GENERIC", "created_at": "2026-12-28T12:01:05Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m1"})},
        ], [{"conversationId": "agy-full", "display": long_msg, "timestamp": 1798459200000}],
            full_rows=[{"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T12:00:00Z", "step_index": 0, "content": long_msg}])
        res = self._run("--channel", "mail", "--to", INV_EMAIL, "--json")
        self.assertEqual(res.returncode, 0)
        self.assertNotIn(INV_EMAIL, res.stdout)
        self.assertNotIn(INV_TEXT, res.stdout)
        effs = json.loads(res.stdout)["effects"]
        self.assertEqual((len(effs), effs[0]["end"], effs[0]["receiver_named_by_owner"]), (1, "sent", "yes"))

    # spec: specs/ap/effect-trace.md#R7
    def test_content_flag_refused_without_tty_and_works_with_tty(self):
        ref = self._run("--content")
        self.assertEqual(ref.returncode, 2)
        self.assertIn("terminal", ref.stderr)
        sms_id = "f00d0001"
        write_jsonl(self.phone_journal, [{"t": "2026-12-28T10:15:00Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True}])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}}), encoding="utf-8")
        master, slave = pty.openpty()
        try:
            proc = subprocess.Popen([sys.executable, "-I", "-B", str(SCRIPT), *self._base_args(), "--content"], stdout=slave, stderr=slave, close_fds=True)
            os.close(slave); slave = -1
            chunks = []
            while select.select([master], [], [], 5.0)[0]:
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
        self.assertIn(INV_DIGITS, out)
        self.assertIn(INV_TEXT, out)

    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    def test_claude_queued_prompt_and_owner_lines_capped_at_three(self):
        sms_id = "abcd9999"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T13:09:59Z", "op": "propose", "id": sms_id, "kind": "sms"},
            {"t": "2026-12-28T13:10:00Z", "op": "result", "id": sms_id, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}}), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-queue.jsonl", [
            cc_human("2026-12-28T13:01:00Z", "msg1"),
            cc_human("2026-12-28T13:02:00Z", f"use {INV_PHONE}"),
            {"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-12-28T13:03:00Z", "content": "<task-notification>skip</task-notification>"},
            {"type": "attachment", "timestamp": "2026-12-28T13:04:00Z", "attachment": {"type": "queued_command", "origin": {"kind": "human"}, "prompt": "queued3"}},
            cc_human("2026-12-28T13:05:00Z", "msg4"),
            cc_use("2026-12-28T13:09:59Z", "t1", "Bash", {"command": "send"}),
            cc_res("2026-12-28T13:10:01Z", "t1", sms_id),
        ])
        eff = json.loads(self._run("--session", "s-queue", "--json").stdout)["effects"][0]
        self.assertEqual(([x["line"] for x in eff["owner_lines"]], eff["receiver_named_by_owner"]), ([2, 4, 5], "yes"))

    # spec: specs/ap/effect-trace.md#R2
    def test_phone_use_without_result_and_edu_abandoned_and_not_found(self):
        use_id, ab_id, nf_id = "beef1111", "aaaaaaaa-1111-2222-3333-444444444444", "bbbbbbbb-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T14:00:00Z", "op": "propose", "id": use_id, "kind": "sms", "by": "a", "digest": "d"},
            {"t": "2026-12-28T14:00:05Z", "op": "use", "id": use_id, "kind": "sms", "uses_left": 0},
        ])
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": ab_id, "tool": "academy_exam_save", "state": "absent", "settledBy": "teacher", "at": "2026-12-28T14:01:00Z"},
            {"kind": "attempt", "attemptId": nf_id, "tool": "academy_exam_assign", "state": "absent", "settledBy": "readback", "at": "2026-12-28T14:02:00Z"},
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[use_id]["end"], by_id[ab_id]["end"], by_id[nf_id]["end"]), ("unknown", "unknown", "not_sent"))

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R8
    def test_budget_timeout_and_grep_failure_never_say_no_session_found(self):
        id_found, id_miss = "cafe0001-1111-2222-3333-444444444444", "cafe0002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:59:59Z", "op": "propose", "id": id_found, "kind": "sms"},
            {"t": "2026-12-28T10:00:00Z", "op": "result", "id": id_found, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T10:00:59Z", "op": "propose", "id": id_miss, "kind": "sms"},
            {"t": "2026-12-28T10:01:00Z", "op": "result", "id": id_miss, "kind": "sms", "ok": True, "sent": True},
        ])
        self._make_agy("agy-hit", [
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T09:59:59Z", "step_index": 0, "tool_calls": [{"name": "run_command", "args": {"cmd": "send"}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:01Z", "step_index": 1, "content": id_found},
        ], [])
        write_jsonl(self.claude_dir / "proj" / "slow-later.jsonl", [cc_res("2026-12-28T10:01:01Z", "t1", id_miss)])
        mod = load_mod("ap_effect_trace_timeout")
        orig_cc = mod._scan_claude
        def slow_cc(p, sid, *a, **kw):
            if sid == "slow-later":
                raise mod.BudgetHit("time_limit")
            return orig_cc(p, sid, *a, **kw)
        mod._scan_claude = slow_cc
        rc, text, _ = self._run_mod(mod, "--max-seconds", "0.5")
        self.assertEqual(rc, 3)
        self.assertIn("agy-hit", text)
        self.assertIn("session not searched to the end", text)
        self.assertNotIn("no session found", text)
        self.assertEqual(self._run("--max-seconds", "0").returncode, 2)
        rc_j, out_j, err_j = self._run_mod(mod, "--max-seconds", "0.5", "--json")
        self.assertEqual((rc_j, err_j), (3, ""))
        by_id = {e["id"]: e for e in json.loads(out_j)["effects"]}
        self.assertEqual((by_id[id_found]["session"], by_id[id_miss]["owner_status"]), ("agy-hit", "session_not_searched_to_end"))
        # Missing grep must exit 3 and never claim no session found.
        no_grep = self._run(env={**os.environ, "PATH": str(self.root / "empty-bin")})
        self.assertEqual(no_grep.returncode, 3)
        self.assertIn("grep: missing", no_grep.stdout)
        self.assertIn("session not searched to the end", no_grep.stdout)
        self.assertNotIn("no session found", no_grep.stdout)
        # Non-0/1 grep exit (e.g. rc=2) must also exit 3 and report failure.
        mod2 = load_mod("ap_effect_trace_grep_err")
        orig_run = subprocess.run
        try:
            subprocess.run = lambda *a, **kw: subprocess.CompletedProcess(a[0], 2, b"", b"grep: err")
            rc_e, out_e, _ = self._run_mod(mod2, "--json")
        finally:
            subprocess.run = orig_run
        self.assertEqual(rc_e, 3)
        de = json.loads(out_e)
        self.assertTrue(any("grep: failed (exit 2)" in u for u in de["unavailable"]))
        self.assertTrue(all(e["owner_status"] == "session_not_searched_to_end" for e in de["effects"]))

    # spec: specs/ap/effect-trace.md#R3
    def test_reader_after_effect_never_wins_and_only_reader_or_stale_is_none(self):
        lid, lid_read, lid_old = "e0010001-1111-2222-3333-444444444444", "e0020001-1111-2222-3333-444444444444", "e0020002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:51Z", "op": "propose", "id": lid, "kind": "sms"},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid_read, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid_old, "kind": "sms", "ok": True, "sent": True},
        ])
        p_r = self._make_agy("agy-reader", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-29T01:00:00Z", "step_index": 0, "content": "audit"},
            {"type": "GENERIC", "created_at": "2026-12-29T01:00:05Z", "step_index": 1, "content": f"journal: {lid}"},
        ], [{"conversationId": "agy-reader", "display": "audit", "timestamp": 1798506000000}])
        p_c = self.claude_dir / "proj" / "claude-caller.jsonl"
        write_jsonl(p_c, [
            cc_human("2026-12-28T09:10:00Z", "send it"),
            cc_use("2026-12-28T09:16:50Z", "p1", "Bash", {"command": "propose"}),
            cc_res("2026-12-28T09:16:51Z", "p1", lid),
            cc_human("2026-12-28T09:16:55Z", "approve"),
            cc_use("2026-12-28T09:17:00Z", "p2", "Bash", {"command": "approve"}),
            cc_res("2026-12-28T09:17:06Z", "p2", f"ok {lid}"),
        ])
        write_jsonl(self.claude_dir / "proj" / "only-reader.jsonl", [
            cc_use("2026-12-29T02:00:01Z", "r1", "Bash", {"command": "cat"}), cc_res("2026-12-29T02:00:02Z", "r1", lid_read),
            cc_use("2026-12-29T02:01:00Z", "r2", "Bash", {"command": "cat"}), cc_res("2026-12-29T02:01:01Z", "r2", lid_read),
        ])
        write_jsonl(self.claude_dir / "proj" / "too-old.jsonl", [
            cc_use("2026-12-27T09:16:00Z", "o1", "Bash", {"command": "old"}), cc_res("2026-12-27T09:16:01Z", "o1", lid_old),
        ])
        os.utime(p_r, (1798506010, 1798506010)); os.utime(p_c, (1798449430, 1798449430))
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[lid]["runtime"], by_id[lid]["session"], by_id[lid]["readers"]), ("claude", "claude-caller", 1))
        self.assertEqual([x["line"] for x in by_id[lid]["owner_lines"]], [1])
        self.assertEqual((by_id[lid_read]["session"], by_id[lid_read]["owner_status"], by_id[lid_read]["readers"]), (None, "not_proven", 1))
        self.assertEqual(by_id[lid_read]["owner_lines"], [])
        self.assertEqual((by_id[lid_old]["session"], by_id[lid_old]["readers"]), (None, 0))
        txt = self._run().stdout
        self.assertIn("who did: no session found", txt)
        self.assertIn("who did: not proven | seen by: claude only-reader", txt)

    # spec: specs/ap/effect-trace.md#R3
    def test_two_pre_effect_sessions_without_propose_are_not_sure_and_post_is_reader(self):
        lid1, lid2, lid3 = "e0030001-1111-2222-3333-444444444444", "e0040001-1111-2222-3333-444444444444", "e0040002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid1, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid2, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid3, "kind": "sms", "ok": True, "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-far.jsonl", [
            cc_use("2026-12-28T09:10:00Z", "f1", "Bash", {"command": "x"}), cc_res("2026-12-28T09:10:01Z", "f1", lid1),
            cc_human("2026-12-28T09:17:10Z", "still open"),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-near.jsonl", [
            cc_use("2026-12-28T09:16:58Z", "n1", "Bash", {"command": "y"}), cc_res("2026-12-28T09:17:02Z", "n1", lid1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-grace.jsonl", [
            cc_use("2026-12-28T09:17:08Z", "g1", "Bash", {"command": "peek"}), cc_res("2026-12-28T09:17:09Z", "g1", lid2),
            cc_use("2026-12-28T09:17:08Z", "g2", "Bash", {"command": "peek"}), cc_res("2026-12-28T09:17:09Z", "g2", lid3),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-before.jsonl", [
            cc_use("2026-12-28T09:16:55Z", "b1", "Bash", {"command": "send"}), cc_res("2026-12-28T09:17:06Z", "b1", lid2),
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[lid1]["session"], by_id[lid1]["owner_status"], by_id[lid1]["readers"], by_id[lid1]["owner_lines"]), (None, "not_proven", 2, []))
        self.assertEqual(by_id[lid1]["seen_by"], [{"runtime": "claude", "session": "s-near"}, {"runtime": "claude", "session": "s-far"}])
        self.assertEqual((by_id[lid2]["session"], by_id[lid2]["owner_status"], by_id[lid2]["readers"], by_id[lid2]["owner_lines"]), (None, "not_proven", 2, []))
        self.assertEqual(by_id[lid2]["seen_by"], [{"runtime": "claude", "session": "s-grace"}, {"runtime": "claude", "session": "s-before"}])
        self.assertEqual((by_id[lid3]["session"], by_id[lid3]["owner_status"], by_id[lid3]["readers"]), (None, "not_proven", 1))
        txt = self._run().stdout
        self.assertIn("who did: not proven | seen by: claude s-near, claude s-far", txt)
        self.assertIn("who did: not proven | seen by: claude s-grace", txt)

    # spec: specs/ap/effect-trace.md#R3
    def test_phone_propose_anchor_beats_nearer_lister_and_ties_are_not_sure(self):
        s1, s2, s3, s4, s5 = "f1000001", "f1000002", "f1000003", "f1000004", "f1000005"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": s1, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": s1, "kind": "sms", "sent": True},
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": s2, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": s2, "kind": "sms", "sent": True},
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": s3, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": s3, "kind": "sms", "sent": True},
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": s4, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": s4, "kind": "sms", "sent": True},
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": s5, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": s5, "kind": "sms", "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-prop.jsonl", [
            cc_human("2026-12-28T09:16:40Z", "propose sms"),
            cc_use("2026-12-28T09:16:48Z", "a1", "Bash", {"command": "phone-propose"}),
            cc_res("2026-12-28T09:16:51Z", "a1", s1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-list.jsonl", [
            cc_human("2026-12-28T09:17:50Z", "list pending"),
            cc_use("2026-12-28T09:18:00Z", "b1", "Bash", {"command": "phone-list"}),
            cc_res("2026-12-28T09:18:01Z", "b1", f"{s1} {s2}"),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-t1.jsonl", [
            cc_use("2026-12-28T09:16:49Z", "t1", "Bash", {"command": "p"}), cc_res("2026-12-28T09:16:51Z", "t1", s2),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-t2.jsonl", [
            cc_use("2026-12-28T09:16:50Z", "t2", "Bash", {"command": "p"}), cc_res("2026-12-28T09:16:51Z", "t2", s2),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-slow-list.jsonl", [
            cc_use("2026-12-28T09:15:00Z", "sl1", "Bash", {"command": "wait"}), cc_res("2026-12-28T09:16:56Z", "sl1", s3),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-first-out.jsonl", [
            cc_use("2026-12-28T09:16:49Z", "fo1", "Bash", {"command": "p"}), cc_res("2026-12-28T09:16:51Z", "fo1", s3),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-fast-list.jsonl", [
            cc_use("2026-12-28T09:16:55Z", "fl1", "Bash", {"command": "ls"}), cc_res("2026-12-28T09:16:56Z", "fl1", s3),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-outside.jsonl", [
            cc_human("2026-12-28T09:13:50Z", "not owner of s4"),
            cc_use("2026-12-28T09:14:00Z", "o1", "Bash", {"command": "x"}), cc_res("2026-12-28T09:14:01Z", "o1", s4),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-lone-lister.jsonl", [
            cc_human("2026-12-28T09:17:50Z", "list pending"),
            cc_use("2026-12-28T09:18:00Z", "ll1", "Bash", {"command": "phone-list"}), cc_res("2026-12-28T09:18:01Z", "ll1", s5),
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[s1]["session"], [x["line"] for x in by_id[s1]["owner_lines"]], by_id[s1]["readers"]), ("s-prop", [1], 1))
        self.assertEqual((by_id[s2]["session"], by_id[s2]["owner_status"], by_id[s2]["readers"], by_id[s2]["owner_lines"]), (None, "not_proven", 3, []))
        self.assertEqual(by_id[s2]["seen_by"], [{"runtime": "claude", "session": "s-list"}, {"runtime": "claude", "session": "s-t2"}, {"runtime": "claude", "session": "s-t1"}])
        self.assertEqual((by_id[s3]["session"], by_id[s3]["readers"]), ("s-first-out", 2))
        self.assertEqual((by_id[s4]["session"], by_id[s4]["owner_status"], by_id[s4]["owner_lines"]), (None, "not_proven", []))
        self.assertEqual(by_id[s4]["seen_by"], [{"runtime": "claude", "session": "s-outside"}])
        self.assertEqual((by_id[s5]["session"], by_id[s5]["owner_status"], by_id[s5]["owner_lines"]), (None, "not_proven", []))
        self.assertEqual(by_id[s5]["seen_by"], [{"runtime": "claude", "session": "s-lone-lister"}])
        txt = self._run().stdout
        self.assertIn("who did: not proven | seen by: claude s-list, claude s-t2, claude s-t1", txt)
        self.assertIn("who did: not proven | seen by: claude s-lone-lister", txt)

    # spec: specs/ap/effect-trace.md#R3
    def test_line_and_edu_ops_doer_beats_nearer_reader_and_ties_are_not_sure(self):
        import datetime as dt
        ms = lambda s: int(dt.datetime.fromisoformat(s.replace("Z", "+00:00")).timestamp() * 1000)
        l1, l2, l3, l4 = "10000000-0000-0000-0000-000000000001", "10000000-0000-0000-0000-000000000002", "10000000-0000-0000-0000-000000000003", "10000000-0000-0000-0000-000000000004"
        e1, e2, e3 = "20000000-0000-0000-0000-000000000001", "20000000-0000-0000-0000-000000000002", "20000000-0000-0000-0000-000000000003"
        self._make_line_db([
            (l1, INV_LINE, "push", INV_TEXT, ms("2026-12-28T09:18:20Z"), "sent"),
            (l2, INV_LINE, "push", INV_TEXT, ms("2026-12-28T09:19:20Z"), "sent"),
            (l3, INV_LINE, "push", INV_TEXT, ms("2026-12-28T09:17:20Z"), "sent"),
            (l4, INV_LINE, "push", INV_TEXT, ms("2026-12-28T09:16:20Z"), "sent"),
        ])
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": e1, "tool": "academy_alimtalk", "state": "persisted", "at": "2026-12-28T09:11:00Z"},
            {"kind": "attempt", "attemptId": e2, "tool": "academy_alimtalk", "state": "persisted", "at": "2026-12-28T09:12:00Z"},
            {"kind": "attempt", "attemptId": e3, "tool": "academy_alimtalk", "state": "persisted", "at": "2026-12-28T09:13:00Z"},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-line-send.jsonl", [
            cc_use("2026-12-28T09:18:10Z", "ls1", "Bash", {"command": "line-ctl send"}), cc_res("2026-12-28T09:18:21Z", "ls1", l1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-line-read.jsonl", [
            cc_use("2026-12-28T09:18:15Z", "lr1", "Bash", {"command": "line-ctl chats"}), cc_res("2026-12-28T09:18:16Z", "lr1", l1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-l1.jsonl", [
            cc_use("2026-12-28T09:19:00Z", "x1", "Bash", {"command": "line-ctl send"}), cc_res("2026-12-28T09:19:01Z", "x1", l2),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-l2.jsonl", [
            cc_use("2026-12-28T09:19:10Z", "x2", "Bash", {"command": "line-ctl send"}), cc_res("2026-12-28T09:19:11Z", "x2", l2),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-line-after.jsonl", [
            cc_use("2026-12-28T09:17:22Z", "la1", "Bash", {"command": "line-ctl send"}), cc_res("2026-12-28T09:17:23Z", "la1", l3),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-edu-send.jsonl", [
            cc_use("2026-12-28T09:10:00Z", "es1", "Bash", {"command": "edu-ops alimtalk send"}), cc_res("2026-12-28T09:10:05Z", "es1", e1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-edu-read.jsonl", [
            cc_use("2026-12-28T09:10:30Z", "er1", "Bash", {"command": "cat attempts.jsonl"}), cc_res("2026-12-28T09:10:31Z", "er1", e1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-e1.jsonl", [
            cc_use("2026-12-28T09:11:00Z", "m1", "mcp__edu__academy_alimtalk", {}), cc_res("2026-12-28T09:11:01Z", "m1", e2),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-e2.jsonl", [
            cc_use("2026-12-28T09:11:30Z", "m2", "mcp__edu__academy_alimtalk", {}), cc_res("2026-12-28T09:11:31Z", "m2", e2),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-line-lone-read.jsonl", [
            cc_human("2026-12-28T09:15:50Z", "check line"),
            cc_use("2026-12-28T09:16:00Z", "llr1", "Bash", {"command": "line-ctl chats"}), cc_res("2026-12-28T09:16:01Z", "llr1", l4),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-edu-lone-read.jsonl", [
            cc_human("2026-12-28T09:12:20Z", "read attempts"),
            cc_use("2026-12-28T09:12:30Z", "elr1", "Bash", {"command": "cat attempts.jsonl"}), cc_res("2026-12-28T09:12:31Z", "elr1", e3),
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[l1]["session"], by_id[l1]["readers"]), ("s-line-send", 1))
        self.assertEqual((by_id[l2]["owner_status"], by_id[l2]["seen_by"], by_id[l2]["owner_lines"]), ("not_proven", [{"runtime": "claude", "session": "s-l2"}, {"runtime": "claude", "session": "s-l1"}], []))
        self.assertEqual((by_id[l3]["session"], by_id[l3]["owner_status"], by_id[l3]["seen_by"]), (None, "not_proven", [{"runtime": "claude", "session": "s-line-after"}]))
        self.assertEqual((by_id[l4]["session"], by_id[l4]["owner_status"], by_id[l4]["seen_by"], by_id[l4]["owner_lines"]), (None, "not_proven", [{"runtime": "claude", "session": "s-line-lone-read"}], []))
        self.assertEqual((by_id[e1]["session"], by_id[e1]["readers"]), ("s-edu-send", 1))
        self.assertEqual((by_id[e2]["owner_status"], by_id[e2]["seen_by"], by_id[e2]["owner_lines"]), ("not_proven", [{"runtime": "claude", "session": "s-e2"}, {"runtime": "claude", "session": "s-e1"}], []))
        self.assertEqual((by_id[e3]["session"], by_id[e3]["owner_status"], by_id[e3]["seen_by"], by_id[e3]["owner_lines"]), (None, "not_proven", [{"runtime": "claude", "session": "s-edu-lone-read"}], []))

    # spec: specs/ap/effect-trace.md#R6
    def test_korean_phone_boundaries_and_no_merge(self):
        mod = load_mod("ap_effect_trace_phone")
        self.assertTrue(mod._rcv_in_text("010-0000-0123", "010-0000-0123 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("01000000123", "010-0000-0123 010-0000-0456"))
        self.assertTrue(mod._rcv_in_text("01000000456", "010-0000-0123 010-0000-0456"))
        self.assertTrue(mod._rcv_in_text("02-123-4567", "02-123-4567 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("02-1234-5678", "02-1234-5678 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("01000000123", "+82-10-0000-0123 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("021234567", "+82 2 123 4567 3시에 보내"))
        self.assertFalse(mod._rcv_in_text("010-0000-0123", "010-0000-01234"))
        self.assertFalse(mod._rcv_in_text("010-0000-0123", "010--0000-0123"))
        self.assertTrue(mod._rcv_in_text("1588-1234", "1588-1234로 보내"))
        self.assertFalse(mod._rcv_in_text("1588-1234", "1588-12345"))
        self.assertFalse(mod._rcv_in_text("1588-1234", "91588-1234"))
        self.assertFalse(mod._rcv_in_text("1588-1234", "1588--1234"))
        self.assertTrue(mod._rcv_in_text("0505-123-4567", "0505-123-4567로 보내"))
        self.assertTrue(mod._rcv_in_text("0505-123-4567", "+82-505-123-4567로 보내"))
        self.assertFalse(mod._rcv_in_text("0505-123-4567", "0505-123-45678"))
        self.assertTrue(mod._rcv_in_text("12345678", "학생 12345678 알림톡 보내"))
        self.assertFalse(mod._rcv_in_text("12345678", "123456789"))
        sms_id = "f2000001"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:10:00Z", "op": "propose", "id": sms_id, "kind": "sms"},
            {"t": "2026-12-28T10:10:01Z", "op": "result", "id": sms_id, "kind": "sms", "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}}), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-ko.jsonl", [
            cc_human("2026-12-28T10:09:00Z", f"{INV_PHONE} 3시에 보내"),
            cc_use("2026-12-28T10:09:59Z", "k1", "Bash", {"command": "propose"}),
            cc_res("2026-12-28T10:10:00Z", "k1", sms_id),
        ])
        eff = json.loads(self._run("--json").stdout)["effects"][0]
        self.assertEqual((eff["session"], eff["receiver_named_by_owner"]), ("s-ko", "yes"))

    # spec: specs/ap/effect-trace.md#R6
    # spec: specs/ap/effect-trace.md#R7
    # spec: specs/ap/effect-trace.md#R8
    def test_receiver_lists_cc_bcc_comma_and_to_filter(self):
        ea, eb, ec, ed = "a@example.invalid", "b@example.invalid", "c@example.invalid", "d@example.invalid"
        write_jsonl(self.claude_dir / "proj" / "s-mail.jsonl", [
            cc_human("2026-12-28T11:00:00Z", f"mail {ea} and {ec}"),
            cc_use("2026-12-28T11:01:00Z", "m1", "mcp__gmail__send_message",
                   {"to": [ea, eb], "cc": ec, "bcc": [{"email": ed}], "subject": "s"}),
            cc_res("2026-12-28T11:01:02Z", "m1", json.dumps({"ok": True, "messageId": "1"})),
            cc_use("2026-12-28T11:02:00Z", "m2", "mcp__gmail__send_message", {"to": f"{ea}, {eb}", "subject": "s2"}),
            cc_res("2026-12-28T11:02:02Z", "m2", json.dumps({"ok": True, "messageId": "2"})),
            cc_human("2026-12-28T11:03:00Z", f"also {eb}"),
            cc_use("2026-12-28T11:04:00Z", "m3", "mcp__gmail__send_message", {"to": f"{ea}, {eb}", "subject": "s3"}),
            cc_res("2026-12-28T11:04:02Z", "m3", json.dumps({"ok": True, "messageId": "3"})),
        ])
        out_j = self._run("--channel", "mail", "--json").stdout
        for addr in (ea, eb, ec, ed):
            self.assertNotIn(addr, out_j)
        by_id = {e["id"]: e for e in json.loads(out_j)["effects"]}
        self.assertEqual(by_id["m1"]["receiver_named_by_owner"], "some (2/4)")
        self.assertEqual([r["named_by_owner"] for r in by_id["m1"]["receivers"]], ["yes", "no", "yes", "no"])
        self.assertEqual(by_id["m2"]["receiver_named_by_owner"], "some (1/2)")
        self.assertEqual([r["named_by_owner"] for r in by_id["m2"]["receivers"]], ["yes", "no"])
        self.assertEqual(by_id["m3"]["receiver_named_by_owner"], "yes")
        txt = self._run("--channel", "mail").stdout
        self.assertIn("receiver named by the owner (number or address): some (2/4)", txt)
        self.assertRegex(txt, r"to=hmac-sha256:[0-9a-f]{12}\(yes\),hmac-sha256:[0-9a-f]{12}\(no\),hmac-sha256:[0-9a-f]{12}\(yes\),hmac-sha256:[0-9a-f]{12}\(no\)")
        for addr, want in ((eb, {"m1", "m2", "m3"}), (ec, {"m1"}), (ed, {"m1"}), ("z@example.invalid", set())):
            got = {e["id"] for e in json.loads(self._run("--channel", "mail", "--to", addr, "--json").stdout)["effects"]}
            self.assertEqual(got, want)

    # spec: specs/ap/effect-trace.md#R3
    def test_sender_ended_before_effect_beats_monitor_3s_after(self):
        lid = "e0050001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:51Z", "op": "propose", "id": lid, "kind": "sms"},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        p_sender = self.claude_dir / "proj" / "s-sender.jsonl"
        p_mon = self.claude_dir / "proj" / "s-monitor.jsonl"
        write_jsonl(p_sender, [
            cc_human("2026-12-28T09:10:00Z", "send"),
            cc_use("2026-12-28T09:16:50Z", "p1", "Bash", {"command": "propose"}),
            cc_res("2026-12-28T09:16:51Z", "p1", lid),
        ])
        write_jsonl(p_mon, [
            cc_human("2026-12-28T09:16:00Z", "watch"),
            cc_use("2026-12-28T09:17:08Z", "m1", "Bash", {"command": "tail"}),
            cc_res("2026-12-28T09:17:09Z", "m1", lid),
            cc_human("2026-12-28T09:17:30Z", "ok"),
        ])
        os.utime(p_sender, (1798449411, 1798449411))  # 09:16:51Z, before effect 09:17:05Z and before --since 09:17:00Z
        os.utime(p_mon, (1798449450, 1798449450))
        eff = json.loads(self._run("--json", since="2026-12-28T09:17:00Z").stdout)["effects"][0]
        self.assertEqual((eff["session"], eff["readers"]), ("s-sender", 1))

    # spec: specs/ap/effect-trace.md#R5
    def test_sidechain_tool_calls_count_but_owner_lines_main_chain_only(self):
        lid_cc, lid_agy = "e0080001-1111-2222-3333-444444444444", "e0080002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:04:55Z", "op": "propose", "id": lid_cc, "kind": "sms"},
            {"t": "2026-12-28T10:05:00Z", "op": "result", "id": lid_cc, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T10:05:55Z", "op": "propose", "id": lid_agy, "kind": "sms"},
            {"t": "2026-12-28T10:06:00Z", "op": "result", "id": lid_agy, "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({lid_cc: {"id": lid_cc, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}}), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-side.jsonl", [
            cc_human("2026-12-28T10:00:00Z", "main order"),
            cc_human("2026-12-28T10:01:00Z", f"subagent {INV_PHONE}", isSidechain=True),
            cc_use("2026-12-28T10:04:50Z", "sc1", "Bash", {"command": "send"}, isSidechain=True),
            cc_res("2026-12-28T10:04:55Z", "sc1", lid_cc, isSidechain=True),
        ])
        self._make_agy("agy-side", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "isSidechain": True, "created_at": "2026-12-28T10:05:00Z", "step_index": 0, "content": "sub prompt"},
            {"type": "PLANNER_RESPONSE", "isSidechain": True, "created_at": "2026-12-28T10:05:50Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "send"}}]},
            {"type": "GENERIC", "isSidechain": True, "created_at": "2026-12-28T10:05:55Z", "step_index": 2, "content": lid_agy},
        ], [{"conversationId": "agy-side", "display": "sub prompt", "timestamp": 1798452300000}])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[lid_cc]["session"], [x["line"] for x in by_id[lid_cc]["owner_lines"]], by_id[lid_cc]["receiver_named_by_owner"]), ("s-side", [1], "no"))
        self.assertEqual((by_id[lid_agy]["session"], by_id[lid_agy]["owner_status"]), ("agy-side", "no_person"))

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R4
    # spec: specs/ap/effect-trace.md#R5
    def test_agy_call_timestamp_non_connector_fifo_and_connector_regex(self):
        lid = "e0060001-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:06Z", "op": "propose", "id": lid, "kind": "sms"},
            {"t": "2026-12-28T10:00:08Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
        ])
        hist_rows = [
            {"conversationId": "agy-ts", "display": "first order", "timestamp": 1798452000000},
            {"conversationId": "agy-ts", "display": "after call", "timestamp": 1798452010000},
            {"conversationId": "agy-fifo", "display": "send mail", "timestamp": 1798452100000},
            {"conversationId": "agy-meta", "display": "resolved", "timestamp": 1798452120000},
        ]
        self._make_agy("agy-ts", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "content": "first order"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:00:05Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "send"}}]},
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:10Z", "step_index": 2, "content": "after call"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:25Z", "step_index": 3, "content": f"id={lid}"},
        ], hist_rows)
        self._make_agy("agy-fifo", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:01:40Z", "step_index": 0, "content": "send mail"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:01:45Z", "step_index": 1, "tool_calls": [
                {"name": "read_file", "args": {"path": "x"}},
                {"name": "mcp__gmail__send_message", "args": {"to": INV_EMAIL}},
                {"name": "mcp__other__send_email", "args": {"to": INV_EMAIL}},
                {"name": "mcp__gmail__send_draft", "args": {"id": "d1"}},
                {"name": "mcp__gmail__create_draft", "args": {"to": INV_EMAIL}},
            ]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:46Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "unrelated"})},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:47Z", "step_index": 3, "content": json.dumps({"ok": False, "error": "boom"})},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:48Z", "step_index": 4, "is_error": True, "content": "sent"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:49Z", "step_index": 5, "content": json.dumps({"ok": True, "messageId": "m2"})},
            {"type": "GENERIC", "created_at": "2026-12-28T10:01:50Z", "step_index": 6, "content": json.dumps({"ok": True, "messageId": "draft"})},
        ], hist_rows)
        self._make_agy("agy-meta", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "isMeta": True, "created_at": "2026-12-28T10:02:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:02:05Z", "step_index": 1, "tool_calls": [{"name": "mcp__gmail__send_message", "args": {"to": INV_EMAIL}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:02:06Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m3"})},
        ], hist_rows, full_rows=[{"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:02:00Z", "step_index": 0, "content": "resolved"}])
        effs = json.loads(self._run("--json").stdout)["effects"]
        by_id = {(e["session"], e["id"]): e for e in effs}
        self.assertEqual((by_id[("agy-ts", lid)]["runtime"], [x["line"] for x in by_id[("agy-ts", lid)]["owner_lines"]]), ("agy", [1]))
        fifo_conns = [e for e in effs if e["session"] == "agy-fifo"]
        self.assertEqual(sorted((e["end"], e["raw_state"]) for e in fifo_conns), [("not_sent", "tool_err"), ("sent", "tool_ok"), ("unknown", "tool_err")])
        self.assertEqual(by_id[("agy-meta", "L2")]["owner_status"], "found")

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R2
    # spec: specs/ap/effect-trace.md#R5
    def test_schema_drift_corrupt_lines_missing_sidecars_and_symlink_reported(self):
        conn = sqlite3.connect(str(self.line_db))
        conn.execute("CREATE TABLE outbound_messages (send_id TEXT, source_id TEXT, text_preview TEXT, sent_at)")
        conn.executemany("INSERT INTO outbound_messages VALUES (?, ?, ?, ?)", [("line-no-state", INV_LINE, "hi", 1798449500000), ("line-bad-ts", INV_LINE, "hi", "not-a-number")])
        conn.commit(); conn.close()
        edu_id = "e0070001-1111-2222-3333-444444444444"
        write_jsonl(self.edu_attempts, [{"kind": "attempt", "attemptId": edu_id, "tool": "academy_alimtalk", "state": "mystery", "at": "2026-12-28T10:00:00Z"}])
        self.phone_proposals.write_text("[]", encoding="utf-8")
        real_j = self.root / "phone" / "real-log.jsonl"
        write_jsonl(real_j, [{"t": "2026-12-28T10:00:00Z", "op": "result", "id": "sym1", "kind": "sms", "ok": True, "sent": True}])
        self.phone_journal.symlink_to(real_j)
        ld = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-miss" / ".system_generated" / "logs"
        write_jsonl(ld / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:00:05Z", "step_index": 1, "tool_calls": [{"name": "mcp__gmail__send_message", "args": {"to": INV_EMAIL}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:06Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m1"})},
        ])
        cc_p = self.claude_dir / "proj" / "s-corrupt.jsonl"
        cc_p.parent.mkdir(parents=True, exist_ok=True)
        cc_p.write_text("{not json\n" + json.dumps(cc_use("2026-12-28T10:05:00Z", "c1", "mcp__gmail__send_message", {"to": INV_EMAIL})) + "\n", encoding="utf-8")
        data = json.loads(self._run("--json").stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual((by_id["line-no-state"]["end"], by_id[edu_id]["end"], by_id[edu_id]["raw_state"]), ("unknown", "unknown", "unknown_state"))
        self.assertNotIn("line-bad-ts", by_id); self.assertNotIn("sym1", by_id)
        unavail = "\n".join(data["unavailable"])
        for want in ("state column missing", "non-numeric sent_at", "phone-proposals: expected JSON object",
                     "phone-journal: unreadable", "agy-history: absent", "agy-full:agy-miss: absent",
                     "claude:s-corrupt: 1 malformed JSON line(s) skipped"):
            self.assertIn(want, unavail)

    # spec: specs/ap/effect-trace.md#R2
    def test_malformed_jsonl_line_in_phone_journal_reported(self):
        self.phone_journal.write_text("{broken\n" + json.dumps({"t": "2026-12-28T10:00:00Z", "op": "result", "id": "ok1", "kind": "sms", "ok": True, "sent": True}) + "\n", encoding="utf-8")
        data = json.loads(self._run("--json").stdout)
        self.assertEqual([e["id"] for e in data["effects"]], ["ok1"])
        self.assertTrue(any("phone-journal: 1 malformed JSON line(s) skipped" in u for u in data["unavailable"]))

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    def test_claude_subagent_files_searched_and_owner_comes_from_parent(self):
        sms_id, parent_sid, orphan_sid = "sub00001", "parent-sess-1", "orphan-sess-2"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": sms_id, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": sms_id, "kind": "sms", "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}}), encoding="utf-8")
        p_parent = self.claude_dir / "proj" / f"{parent_sid}.jsonl"
        write_jsonl(p_parent, [cc_human("2026-12-27T20:00:00Z", f"text {INV_PHONE}")])
        os.utime(p_parent, (1798401600, 1798401600))  # 2026-12-27T20:00:00Z, older than --since
        write_jsonl(self.claude_dir / "proj" / parent_sid / "subagents" / "agent-1.jsonl", [
            cc_human("2026-12-28T09:16:40Z", "sub prompt 010-9999-9999"),
            cc_use("2026-12-28T09:16:48Z", "sa1", "Bash", {"command": "phone-propose"}),
            cc_res("2026-12-28T09:16:51Z", "sa1", sms_id),
        ])
        write_jsonl(self.claude_dir / "proj" / orphan_sid / "subagents" / "nested" / "agent-2.jsonl", [
            cc_human("2026-12-28T09:21:00Z", "sub prompt"),
            cc_use("2026-12-28T09:21:05Z", "oa1", "mcp__gmail__send_message", {"to": INV_EMAIL}),
            cc_res("2026-12-28T09:21:06Z", "oa1", json.dumps({"ok": True, "messageId": "m-o"})),
        ])
        data = json.loads(self._run("--json").stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual((by_id[sms_id]["session"], [x["line"] for x in by_id[sms_id]["owner_lines"]], by_id[sms_id]["receiver_named_by_owner"]), (parent_sid, [1], "yes"))
        self.assertEqual((by_id["oa1"]["session"], by_id["oa1"]["owner_status"], by_id["oa1"]["owner_lines"]), (orphan_sid, "parent_missing", []))
        self.assertIn("parent session file absent", self._run().stdout)

    # spec: specs/ap/effect-trace.md#R4
    def test_connector_outcomes_and_agy_truncated_tool_output_alignment(self):
        write_jsonl(self.claude_dir / "proj" / "s-conn.jsonl", [
            cc_use("2026-12-28T11:00:00Z", "c1", "mcp__slack__post_message", {"channel": "C1"}),
            cc_res("2026-12-28T11:00:01Z", "c1", json.dumps({"id": "1", "message": {"text": "the build failed"}})),
            cc_use("2026-12-28T11:00:10Z", "c2", "mcp__slack__post_message", {"channel": "C1"}),
            cc_res("2026-12-28T11:00:11Z", "c2", json.dumps({"id": "2", "message": {"text": "already sent, shared and posted"}})),
            cc_use("2026-12-28T11:00:20Z", "c3", "mcp__gmail__send_message", {"to": INV_EMAIL}),
            {"type": "user", "timestamp": "2026-12-28T11:00:21Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c3", "is_error": True, "content": "Request timed out after 30s"}]}},
            cc_use("2026-12-28T11:00:30Z", "c4", "mcp__gmail__send_message", {"to": INV_EMAIL}),
            {"type": "user", "timestamp": "2026-12-28T11:00:31Z", "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "c4", "is_error": True, "content": "User rejected tool call"}]}},
            cc_use("2026-12-28T11:00:40Z", "c5", "mcp__gmail__send_message", {"to": INV_EMAIL}),
            cc_res("2026-12-28T11:00:41Z", "c5", json.dumps({"ok": False, "error": "connection reset"})),
            cc_use("2026-12-28T11:00:50Z", "c6", "mcp__gmail__send_message", {"to": INV_EMAIL}),
            cc_res("2026-12-28T11:00:51Z", "c6", json.dumps({"ok": False, "error": "invalid recipient"})),
        ])
        self._make_agy("agy-trunc-align", [
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T11:01:00Z", "step_index": 0, "tool_calls": [
                {"name": "mcp__slack__post_message", "args": {"channel": "C1"}},
                {"name": "mcp__gmail__send_message", "args": {"to": INV_EMAIL}},
            ]},
            {"type": "GENERIC", "created_at": "2026-12-28T11:01:01Z", "step_index": 1, "truncated_fields": ["content"], "content": "cut"},
            {"type": "GENERIC", "created_at": "2026-12-28T11:01:02Z", "step_index": 2, "content": json.dumps({"ok": True, "messageId": "m-after"})},
        ], [], full_rows=[])
        effs = json.loads(self._run("--json").stdout)["effects"]
        by_key = {(e["session"], e["id"]): e for e in effs}
        self.assertEqual(by_key[("s-conn", "c1")]["end"], "unknown")
        self.assertEqual(by_key[("s-conn", "c2")]["end"], "unknown")
        self.assertEqual(by_key[("s-conn", "c3")]["end"], "unknown")
        self.assertEqual(by_key[("s-conn", "c4")]["end"], "not_sent")
        self.assertEqual(by_key[("s-conn", "c5")]["end"], "unknown")
        self.assertEqual(by_key[("s-conn", "c6")]["end"], "not_sent")
        agy_c = sorted((e["channel"], e["end"]) for e in effs if e["session"] == "agy-trunc-align")
        self.assertEqual(agy_c, [("mail", "sent"), ("slack", "unknown")])

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R8
    def test_no_id_and_to_filter_missing_proposal_reported(self):
        self._make_line_db([(None, INV_LINE, "push", INV_TEXT, 1798449500000, "sent")])
        write_jsonl(self.phone_journal, [{"t": "2026-12-28T10:00:00Z", "op": "result", "id": "goneprop", "kind": "sms", "sent": True}])
        data = json.loads(self._run("--json").stdout)
        by_ch = {e["channel"]: e for e in data["effects"]}
        self.assertEqual(by_ch["line"]["owner_status"], "no_id")
        txt = self._run().stdout
        self.assertIn("who did: no id to search for", txt)
        filtered = json.loads(self._run("--to", INV_PHONE, "--json").stdout)
        self.assertTrue(any("to-filter: 1 row(s) with no known receiver skipped" in u for u in filtered["unavailable"]))


if __name__ == "__main__":
    unittest.main()
