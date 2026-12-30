"""Tests of scripts/ap-effect-trace using only invented ledgers and session records."""
import datetime as dt, importlib.machinery, importlib.util, json, os, pty, select, sqlite3, subprocess, sys, tempfile, unittest
from io import StringIO
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-effect-trace"
INV_PHONE, INV_DIGITS, INV_NAME = "010-0000-0123", "01000000123", "FakePerson Alpha"
INV_LINE, INV_TEXT, INV_PUPIL = "Udeadbeef000000000000000000000001", "Synthetic secret greeting 98765", "syn-pupil-999"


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
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T09:16:49Z", "step_index": 1,
             "tool_calls": [{"name": "run_command", "args": {"CommandLine": "python3 -c 'ph_propose_sms()'"}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T09:16:51Z", "step_index": 2, "content": f"proposed id={sms_id}"},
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
        self.assertEqual(data["note"], "The records show where an id stands; they do not prove who acted: every session on this host is root.")
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual((by_id[sms_id]["first"]["runtime"], by_id[sms_id]["first"]["session"], by_id[sms_id]["first"]["after_the_act"], by_id[sms_id]["end"], by_id[sms_id]["receiver_named_by_owner"]),
                         ("agy", agy_cid, False, "sent", "yes"))
        self.assertEqual((by_id[line_id]["first"]["runtime"], by_id[line_id]["first"]["session"], by_id[line_id]["first"]["after_the_act"], by_id[line_id]["end"], by_id[line_id]["receiver_named_by_owner"]),
                         ("claude", cc_sid, False, "sent", "yes"))
        self.assertEqual((by_id[edu_id]["first"], by_id[edu_id]["also_in"], by_id[edu_id]["channel"], by_id[edu_id]["end"], by_id[edu_id]["receiver_named_by_owner"]),
                         (None, [], "alimtalk", "sent", "not checked"))
        self.assertEqual(by_id[edu_id]["receivers"][0]["named_by_owner"], "not checked")
        self.assertFalse(by_id[sms_id]["search_incomplete"])
        self.assertRegex(by_id[sms_id]["to_hmac"], r"^[0-9a-f]{64}$")
        for want in ("PC", "line-ctl send", "phone-approve", "symlinked", "unchanged since --since", "24 h", "Antigravity", "parent is not named", "mail, slack, share, calendar", "calls inside scripts"):
            self.assertTrue(any(want in line for line in data["cannot_see"]), want)
        txt = self._run()
        self.assertEqual(txt.returncode, 0, txt.stderr)
        lines = txt.stdout.splitlines()
        self.assertEqual(lines[0], "The records show where an id stands; they do not prove who acted: every session on this host is root.")
        for leaked in (INV_PHONE, INV_DIGITS, INV_NAME, INV_LINE, INV_TEXT, INV_PUPIL, "FakeOwner"):
            self.assertNotIn(leaked, txt.stdout)
        for bad in ("who did", "who wanted", "not_proven"):
            self.assertNotIn(bad, txt.stdout); self.assertNotIn(bad, res.stdout)
        self.assertNotRegex(txt.stdout, r"(?i)\bproven\b"); self.assertNotRegex(res.stdout, r"(?i)\bproven\b")
        self.assertIn("no record holds this id", txt.stdout)
        self.assertIn("receiver written in one of them (number or address): yes", txt.stdout)
        self.assertIn("receiver written in one of them (number or address): not checked", txt.stdout)
        self.assertNotIn("receiver written in one of them (number or address): no\n", txt.stdout)
        self.assertRegex(txt.stdout, r"to=hmac-sha256:[0-9a-f]{12}(?:\s|$)")
        self.assertNotRegex(txt.stdout, r"to=hmac-sha256:[0-9a-f]{13}")
        self.assertEqual(sum(1 for ln in lines if ln.startswith(("messages of a person in that session before that line:", "first in the records:", "what:", "end:"))), 12)
        self.assertEqual(self._run("--channel", "mail").returncode, 2)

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
            cc_use("2026-12-28T10:10:00Z", "t1", "Bash", {"command": "python3 -c 'ph_propose_sms()'"}),
            cc_res("2026-12-28T10:10:02Z", "t1", sms_id),
        ])
        eff = json.loads(self._run("--json").stdout)["effects"][0]
        self.assertEqual((eff["session"], eff["receiver_named_by_owner"]), ("s-stranger", "no"))

    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    def test_headless_and_unverified_agy_report_no_person_and_not_checked(self):
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:59:59Z", "op": "propose", "id": "dead0001", "kind": "sms"},
            {"t": "2026-12-28T11:00:00Z", "op": "result", "id": "dead0001", "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T11:00:59Z", "op": "propose", "id": "dead0002", "kind": "sms"},
            {"t": "2026-12-28T11:01:00Z", "op": "result", "id": "dead0002", "kind": "sms", "ok": True, "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            "dead0001": {"id": "dead0001", "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}},
            "dead0002": {"id": "dead0002", "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}},
        }), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "headless-s.jsonl", [
            cc_human("2026-12-28T10:59:00Z", "run job", entrypoint="sdk"),
            cc_use("2026-12-28T10:59:59Z", "t1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T11:00:01Z", "t1", "dead0001"),
        ])
        self._make_agy("agy-no-hist", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T11:00:30Z", "step_index": 0, "content": "delegated"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T11:00:59Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "ph_propose_sms"}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T11:01:01Z", "step_index": 2, "content": "dead0002"},
        ], [])
        txt = self._run().stdout
        self.assertEqual(txt.count("no person in this session"), 2)
        self.assertEqual(txt.count("receiver written in one of them (number or address): not checked"), 2)
        effs = json.loads(self._run("--json").stdout)["effects"]
        self.assertTrue(all(e["receiver_named_by_owner"] == "not checked" for e in effs))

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
        self._make_agy("agy-trunc-id", [
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T12:00:00Z", "step_index": 0,
             "tool_calls": [{"name": "run_command", "args": {"CommandLine": "ph_propose_sms"}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T12:00:02Z", "step_index": 1, "truncated_fields": ["content"], "content": "cut"},
        ], [], full_rows=[{"type": "GENERIC", "created_at": "2026-12-28T12:00:02Z", "step_index": 1, "content": f"id={lid_agy}"}])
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
        txt = self._run().stdout
        self.assertIn("id=invalid", txt)
        self.assertNotIn("bad\nid", txt)

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R8
    def test_grep_chunking_and_partial_batch_failure(self):
        id1, id2 = "chunk001", "chunk002"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:05Z", "op": "result", "id": id1, "kind": "sms", "sent": True},
            {"t": "2026-12-28T10:01:05Z", "op": "result", "id": id2, "kind": "sms", "sent": True},
        ])
        for i in range(4):
            write_jsonl(self.claude_dir / "proj" / f"s-pad-{i}.jsonl", [cc_human("2026-12-28T10:00:00Z", "pad")])
        write_jsonl(self.claude_dir / "proj" / "s-hit-1.jsonl", [
            cc_use("2026-12-28T10:00:01Z", "p1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T10:00:02Z", "p1", id1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-hit-2.jsonl", [
            cc_use("2026-12-28T10:01:01Z", "p2", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T10:01:02Z", "p2", id2),
        ])
        mod = load_mod("ap_effect_trace_chunk")
        mod.GREP_ARG_BYTES = 120
        calls, orig_run = [], subprocess.run
        def spy_run(cmd, *a, **kw):
            calls.append(cmd)
            return orig_run(cmd, *a, **kw)
        try:
            subprocess.run = spy_run
            rc, out, _ = self._run_mod(mod, "--json")
        finally:
            subprocess.run = orig_run
        self.assertEqual(rc, 0)
        self.assertGreater(len(calls), 1)
        by_id = {e["id"]: e for e in json.loads(out)["effects"]}
        self.assertEqual((by_id[id1]["session"], by_id[id2]["session"]), ("s-hit-1", "s-hit-2"))
        # Fail a later batch: earlier match stays marked incomplete and unread counts remaining files.
        n_call = [0]
        def fail_second(cmd, *a, **kw):
            n_call[0] += 1
            if n_call[0] == 2:
                return subprocess.CompletedProcess(cmd, 2, b"", b"grep: err")
            return orig_run(cmd, *a, **kw)
        mod2 = load_mod("ap_effect_trace_chunk_fail")
        mod2.GREP_ARG_BYTES = 120
        try:
            subprocess.run = fail_second
            rc2, out2, _ = self._run_mod(mod2, "--json")
        finally:
            subprocess.run = orig_run
        self.assertEqual(rc2, 3)
        d2 = json.loads(out2)
        self.assertGreater(d2["stopped"]["unread_sessions"], 0)
        self.assertTrue(all(e["search_incomplete"] for e in d2["effects"]))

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
            cc_use("2026-12-28T13:09:59Z", "t1", "Bash", {"command": "ph_propose_sms"}),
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
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T09:59:59Z", "step_index": 0, "tool_calls": [{"name": "run_command", "args": {"cmd": "ph_propose_sms"}}]},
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
        self.assertIn("first in the records: agy agy-hit L2@2026-12-28T10:00:01Z (not searched to the end)", text)
        self.assertIn("not searched to the end", text)
        self.assertNotIn("no record holds this id", text)
        self.assertEqual(self._run("--max-seconds", "0").returncode, 2)
        rc_j, out_j, err_j = self._run_mod(mod, "--max-seconds", "0.5", "--json")
        self.assertEqual((rc_j, err_j), (3, ""))
        by_id = {e["id"]: e for e in json.loads(out_j)["effects"]}
        self.assertEqual((by_id[id_found]["session"], by_id[id_found]["search_incomplete"]), ("agy-hit", True))
        self.assertEqual((by_id[id_miss]["owner_status"], by_id[id_miss]["receiver_named_by_owner"], by_id[id_miss]["search_incomplete"]),
                         ("session_not_searched_to_end", "not checked", True))
        # Missing grep must exit 3 and never claim no record holds this id.
        no_grep = self._run(env={**os.environ, "PATH": str(self.root / "empty-bin")})
        self.assertEqual(no_grep.returncode, 3)
        self.assertIn("grep: missing", no_grep.stdout)
        self.assertIn("not searched to the end", no_grep.stdout)
        self.assertNotIn("no record holds this id", no_grep.stdout)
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
        self.assertTrue(all(e["owner_status"] == "session_not_searched_to_end" and e["search_incomplete"] for e in de["effects"]))

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    # spec: specs/ap/effect-trace.md#R8
    def test_budget_hit_before_subagent_parent_counts_parent_and_says_not_checked(self):
        s1, s2, parent_sid = "bsub0001", "bsub0002", "parent-budget-1"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:17:00Z", "op": "result", "id": s1, "kind": "sms", "sent": True},
            {"t": "2026-12-28T09:17:05Z", "op": "result", "id": s2, "kind": "sms", "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            s1: {"id": s1, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}},
            s2: {"id": s2, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}},
        }), encoding="utf-8")
        p_parent = self.claude_dir / "proj" / f"{parent_sid}.jsonl"
        write_jsonl(p_parent, [cc_human("2026-12-27T20:00:00Z", f"text {INV_PHONE}")])
        os.utime(p_parent, (1798401600, 1798401600))
        write_jsonl(self.claude_dir / "proj" / parent_sid / "subagents" / "agent-1.jsonl", [
            cc_use("2026-12-28T09:16:48Z", "sa1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T09:16:51Z", "sa1", s1),
            cc_use("2026-12-28T09:16:52Z", "sa2", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T09:16:53Z", "sa2", s2),
        ])
        mod = load_mod("ap_effect_trace_parent_budget")
        orig_cc = mod._scan_claude
        def stop_on_parent(p, sid, *a, **kw):
            if not kw.get("is_subagent"):
                raise mod.BudgetHit("time_limit")
            return orig_cc(p, sid, *a, **kw)
        mod._scan_claude = stop_on_parent
        rc, txt, _ = self._run_mod(mod)
        self.assertEqual(rc, 3)
        self.assertIn("messages of a person in that session before that line: not checked (not searched to the end)", txt)
        self.assertIn("receiver written in one of them (number or address): not checked", txt)
        self.assertIn(f"first in the records: claude {parent_sid} L2@2026-12-28T09:16:51Z (not searched to the end)", txt)
        self.assertNotIn("none before that line", txt)
        self.assertIn("stopped (time_limit): 1 session record(s) not read", txt)
        rc_j, out_j, _ = self._run_mod(mod, "--json")
        self.assertEqual(rc_j, 3)
        dj = json.loads(out_j)
        self.assertEqual(dj["stopped"], {"reason": "time_limit", "unread_sessions": 1})
        for e in dj["effects"]:
            self.assertEqual((e["session"], e["owner_status"], e["receiver_named_by_owner"], e["search_incomplete"]),
                             (parent_sid, "session_not_searched_to_end", "not checked", True))
            self.assertEqual(e["receivers"][0]["named_by_owner"], "not checked")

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
            cc_use("2026-12-28T09:16:50Z", "p1", "Bash", {"command": "ph_propose_sms"}),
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
        self.assertEqual((by_id[lid]["first"]["runtime"], by_id[lid]["first"]["session"], by_id[lid]["first"]["after_the_act"], len(by_id[lid]["also_in"])), ("claude", "claude-caller", False, 1))
        self.assertEqual([x["line"] for x in by_id[lid]["owner_lines"]], [1])
        self.assertEqual((by_id[lid_read]["first"]["session"], by_id[lid_read]["first"]["after_the_act"], by_id[lid_read]["owner_status"], by_id[lid_read]["also_in"], by_id[lid_read]["receiver_named_by_owner"]),
                         ("only-reader", True, "after_the_act", [], "not checked"))
        self.assertEqual(by_id[lid_read]["owner_lines"], [])
        self.assertEqual((by_id[lid_old]["first"], by_id[lid_old]["also_in"], by_id[lid_old]["receiver_named_by_owner"]), (None, [], "not checked"))
        txt = self._run().stdout
        self.assertIn("first in the records: no record holds this id", txt)
        self.assertIn("first in the records: claude only-reader L2@2026-12-29T02:00:02Z (after the act)", txt)
        self.assertIn("messages of a person in that session before that line: not checked (first place is after the act) | receiver written in one of them (number or address): not checked (first place is after the act)", txt)

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R6
    def test_earliest_place_wins_ties_after_act_boundary_and_socket_heredoc(self):
        s_sock, s_tie, s_early, s_120, s_121, s_tie_late = (f"f100000{i}" for i in range(1, 7))
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": s, "kind": "sms", "sent": True}
            for s in (s_sock, s_tie, s_early, s_120, s_121, s_tie_late)
        ])
        self.phone_proposals.write_text(json.dumps({s: {"id": s, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}}
                                                    for s in (s_sock, s_tie, s_early, s_120, s_121, s_tie_late)}), encoding="utf-8")
        # Real-world heredoc writing JSON to a socket: first place, messages, receiver yes.
        heredoc = "python3 - <<'EOF'\nimport json, socket\ns = socket.socket(socket.AF_UNIX)\ns.connect('/tmp/fake-phone.sock')\ns.sendall((json.dumps({'fn': 'ph_propose_sms', 'to': '01000000123'}) + '\\n').encode())\nprint(s.recv(4096).decode())\nEOF"
        write_jsonl(self.claude_dir / "proj" / "s-sock.jsonl", [
            cc_human("2026-12-28T09:16:40Z", f"text {INV_PHONE}"),
            cc_use("2026-12-28T09:16:48Z", "a1", "Bash", {"command": heredoc}),
            cc_res("2026-12-28T09:16:51Z", "a1", json.dumps({"ok": True, "id": s_sock})),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-list.jsonl", [
            cc_human("2026-12-28T09:17:50Z", "list pending"),
            cc_use("2026-12-28T09:18:00Z", "b1", "Bash", {"command": "phone-list"}),
            cc_res("2026-12-28T09:18:01Z", "b1", f"{s_sock} {s_tie}"),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-t1.jsonl", [
            cc_res("2026-12-28T09:16:51Z", "t1", s_tie),
            cc_res("2026-12-28T09:22:01Z", "tl1", s_tie_late),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-t2.jsonl", [
            cc_res("2026-12-28T09:16:51Z", "t2", s_tie),
            cc_res("2026-12-28T09:22:01Z", "tl2", s_tie_late),
        ])
        # Earlier line time wins even when another call started earlier.
        write_jsonl(self.claude_dir / "proj" / "s-slow.jsonl", [
            cc_use("2026-12-28T09:15:00Z", "sp1", "Bash", {"command": "x"}), cc_res("2026-12-28T09:16:56Z", "sp1", s_early),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-first.jsonl", [
            cc_use("2026-12-28T09:16:49Z", "fo1", "Bash", {"command": "y"}), cc_res("2026-12-28T09:16:51Z", "fo1", s_early),
        ])
        # Exact 120s boundary: +120s is checked, +121s is after the act.
        write_jsonl(self.claude_dir / "proj" / "s-edge.jsonl", [
            cc_human("2026-12-28T09:19:00Z", f"send to {INV_PHONE}"),
            cc_res("2026-12-28T09:22:00Z", "e120", s_120),
            cc_res("2026-12-28T09:22:01Z", "e121", s_121),
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[s_sock]["first"]["session"], by_id[s_sock]["first"]["after_the_act"], [x["line"] for x in by_id[s_sock]["owner_lines"]], len(by_id[s_sock]["also_in"]), by_id[s_sock]["receiver_named_by_owner"]),
                         ("s-sock", False, [1], 1, "yes"))
        self.assertNotIn("call", by_id[s_sock]["first"])
        self.assertEqual((by_id[s_tie]["owner_status"], by_id[s_tie]["owner_lines"], by_id[s_tie]["receiver_named_by_owner"]), ("tied", [], "not checked"))
        self.assertEqual((by_id[s_tie]["first"]["session"], [x["session"] for x in by_id[s_tie]["also_in"]]), ("s-t1", ["s-t2", "s-list"]))
        self.assertEqual((by_id[s_early]["first"]["session"], len(by_id[s_early]["also_in"])), ("s-first", 1))
        self.assertEqual((by_id[s_120]["first"]["after_the_act"], by_id[s_120]["owner_status"], [x["line"] for x in by_id[s_120]["owner_lines"]], by_id[s_120]["receiver_named_by_owner"]),
                         (False, "found", [1], "yes"))
        self.assertEqual((by_id[s_121]["first"]["after_the_act"], by_id[s_121]["owner_status"], by_id[s_121]["owner_lines"], by_id[s_121]["receiver_named_by_owner"]),
                         (True, "after_the_act", [], "not checked"))
        self.assertEqual((by_id[s_tie_late]["first"]["after_the_act"], by_id[s_tie_late]["owner_status"]), (True, "after_the_act"))
        txt = self._run().stdout
        self.assertIn("first in the records: claude s-t1 L1@2026-12-28T09:16:51Z, claude s-t2 L1@2026-12-28T09:16:51Z | also in: claude s-list L3@2026-12-28T09:18:01Z", txt)
        self.assertIn("first in the records: claude s-t1 L2@2026-12-28T09:22:01Z, claude s-t2 L2@2026-12-28T09:22:01Z (after the act)", txt)

    # spec: specs/ap/effect-trace.md#R6
    def test_receiver_phone_boundaries_international_and_numeric_keys(self):
        mod = load_mod("ap_effect_trace_phone")
        self.assertTrue(mod._rcv_in_text("010-0000-0123", "010-0000-0123 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("01000000123", "010-0000-0123 010-0000-0456"))
        self.assertTrue(mod._rcv_in_text("01000000456", "010-0000-0123 010-0000-0456"))
        self.assertTrue(mod._rcv_in_text("02-123-4567", "02-123-4567 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("02-1234-5678", "02-1234-5678 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("01000000123", "+82-10-0000-0123 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("01000000123", "821000000123 3시에 보내"))
        self.assertTrue(mod._rcv_in_text("01000000123", "+82-010-0000-0123 3시에 보내"))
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
        # International and 82-prefixed numbers / numeric student keys.
        self.assertTrue(mod._rcv_in_text("+14155551234", "+14155551234로 보내"))
        self.assertTrue(mod._rcv_in_text("+14155551234", "14155551234로 보내"))
        self.assertTrue(mod._rcv_in_text("+14155551234", "+1-415-555-1234로 보내"))
        self.assertFalse(mod._rcv_in_text("+14155551234", "9+14155551234"))
        self.assertFalse(mod._rcv_in_text("+14155551234", "++14155551234"))
        self.assertFalse(mod._rcv_in_text("+14155551234", "+141555512345"))
        self.assertTrue(mod._rcv_in_text("821012345678", "821012345678로 보내"))
        self.assertTrue(mod._rcv_in_text("821012345678", "+82-10-1234-5678"))
        self.assertTrue(mod._rcv_in_text("821012345678", "010-1234-5678"))
        self.assertTrue(mod._rcv_in_text("821012345678", "82 010-1234-5678"))
        self.assertTrue(mod._rcv_in_text("8212345678", "학생 8212345678 알림톡 보내"))
        self.assertFalse(mod._rcv_in_text("8212345678", "82123456789"))
        self.assertFalse(mod._rcv_in_text("8212345678", "98212345678"))
        # Names are not checked; keys and LINE ids require boundaries.
        self.assertIsNone(mod._rcv_in_text("몽룡", "이몽룡에게 보내"))
        self.assertIsNone(mod._rcv_in_text("Al", "also send"))
        self.assertIsNone(mod._rcv_in_text("Foo2", "Foo2", allow_key=False))
        self.assertFalse(mod._rcv_in_text("pupil-1", "pupil-10"))
        self.assertTrue(mod._rcv_in_text("pupil-1", "send to pupil-1 now"))
        self.assertFalse(mod._rcv_in_text(INV_LINE, INV_LINE + "0"))
        self.assertTrue(mod._rcv_in_text(INV_LINE, f"reply {INV_LINE}!"))
        # End-to-end Kakao friend name reports not checked even when contained in owner text.
        k_id = "f2000002"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:12:00Z", "op": "propose", "id": k_id, "kind": "kakao"},
            {"t": "2026-12-28T10:12:01Z", "op": "result", "id": k_id, "kind": "kakao", "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({k_id: {"id": k_id, "kind": "kakao", "payload": {"friend": "몽룡", "text": INV_TEXT}}}), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-kakao-name.jsonl", [
            cc_human("2026-12-28T10:11:00Z", "이몽룡에게 연락해"),
            cc_use("2026-12-28T10:11:59Z", "kk1", "Bash", {"command": "ph_propose_kakao"}),
            cc_res("2026-12-28T10:12:00Z", "kk1", k_id),
        ])
        k_eff = json.loads(self._run("--channel", "kakao", "--json").stdout)["effects"][0]
        self.assertEqual((k_eff["first"]["session"], k_eff["receiver_named_by_owner"], k_eff["receivers"][0]["named_by_owner"]),
                         ("s-kakao-name", "not checked", "not checked"))
        sms_id = "f2000001"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:10:00Z", "op": "propose", "id": sms_id, "kind": "sms"},
            {"t": "2026-12-28T10:10:01Z", "op": "result", "id": sms_id, "kind": "sms", "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": "+14155551234", "text": INV_TEXT}}}), encoding="utf-8")
        write_jsonl(self.claude_dir / "proj" / "s-ko.jsonl", [
            cc_human("2026-12-28T10:09:00Z", "+14155551234 3시에 보내"),
            cc_use("2026-12-28T10:09:59Z", "k1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T10:10:00Z", "k1", sms_id),
        ])
        eff = json.loads(self._run("--json").stdout)["effects"][0]
        self.assertEqual((eff["session"], eff["receiver_named_by_owner"]), ("s-ko", "yes"))

    # spec: specs/ap/effect-trace.md#R6
    # spec: specs/ap/effect-trace.md#R7
    # spec: specs/ap/effect-trace.md#R8
    def test_edu_targets_multi_receiver_and_to_filter(self):
        ea, eb, ec = "8212345678", "8212345679", "8212345680"
        eid = "edutgt01-1111-2222-3333-444444444444"
        write_jsonl(self.edu_attempts, [
            {"kind": "attempt", "attemptId": eid, "tool": "academy_alimtalk", "state": "persisted",
             "at": "2026-12-28T11:02:00Z", "targets": [ea, eb, ec]},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-edu.jsonl", [
            cc_human("2026-12-28T11:00:00Z", f"send to {ea} and {ec}"),
            cc_use("2026-12-28T11:01:00Z", "e1", "Bash", {"command": "edu-ops alimtalk send"}),
            cc_res("2026-12-28T11:01:02Z", "e1", eid),
        ])
        out_j = self._run("--channel", "alimtalk", "--json").stdout
        for k in (ea, eb, ec):
            self.assertNotIn(k, out_j)
        eff = json.loads(out_j)["effects"][0]
        self.assertEqual(eff["receiver_named_by_owner"], "some (2/3)")
        self.assertEqual([r["named_by_owner"] for r in eff["receivers"]], ["yes", "no", "yes"])
        txt = self._run("--channel", "alimtalk").stdout
        self.assertIn("receiver written in one of them (number or address): some (2/3)", txt)
        self.assertRegex(txt, r"to=hmac-sha256:[0-9a-f]{12}\(yes\),hmac-sha256:[0-9a-f]{12}\(no\),hmac-sha256:[0-9a-f]{12}\(yes\)")
        self.assertEqual(len(json.loads(self._run("--channel", "alimtalk", "--to", eb, "--json").stdout)["effects"]), 1)
        self.assertEqual(len(json.loads(self._run("--channel", "alimtalk", "--to", "99999999", "--json").stdout)["effects"]), 0)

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
            cc_use("2026-12-28T09:16:50Z", "p1", "Bash", {"command": "ph_propose_sms"}),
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
        self.assertEqual((eff["first"]["session"], eff["first"]["after_the_act"], len(eff["also_in"])), ("s-sender", False, 1))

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
            cc_use("2026-12-28T10:04:50Z", "sc1", "Bash", {"command": "ph_propose_sms"}, isSidechain=True),
            cc_res("2026-12-28T10:04:55Z", "sc1", lid_cc, isSidechain=True),
        ])
        self._make_agy("agy-side", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "isSidechain": True, "created_at": "2026-12-28T10:05:00Z", "step_index": 0, "content": "sub prompt"},
            {"type": "PLANNER_RESPONSE", "isSidechain": True, "created_at": "2026-12-28T10:05:50Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "ph_propose_sms"}}]},
            {"type": "GENERIC", "isSidechain": True, "created_at": "2026-12-28T10:05:55Z", "step_index": 2, "content": lid_agy},
        ], [{"conversationId": "agy-side", "display": "sub prompt", "timestamp": 1798452300000}])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[lid_cc]["session"], [x["line"] for x in by_id[lid_cc]["owner_lines"]], by_id[lid_cc]["receiver_named_by_owner"]), ("s-side", [1], "no"))
        self.assertEqual((by_id[lid_agy]["session"], by_id[lid_agy]["owner_status"], by_id[lid_agy]["receiver_named_by_owner"]), ("agy-side", "no_person", "not checked"))

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    def test_agy_uses_record_timestamp_not_embedded_created_at_or_planner(self):
        lid, lid2 = "e0060001-1111-2222-3333-444444444444", "e0060002-1111-2222-3333-444444444444"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:08Z", "op": "result", "id": lid, "kind": "sms", "ok": True, "sent": True},
            {"t": "2026-12-28T10:04:08Z", "op": "result", "id": lid2, "kind": "sms", "ok": True, "sent": True},
        ])
        hist_rows = [
            {"conversationId": "agy-ts", "display": "first order", "timestamp": 1798452000000},
            {"conversationId": "agy-ts", "display": "second order", "timestamp": 1798452010000},
        ]
        self._make_agy("agy-ts", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "content": "first order"},
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:00:05Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "x"}}]},
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:10Z", "step_index": 2, "content": "second order"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:25Z", "step_index": 3, "content": f"Created At: 2026-12-28T09:00:00Z\nid={lid}"},
        ], hist_rows)
        self._make_agy("agy-system", [
            {"type": "GENERIC", "source": "SYSTEM", "created_at": "2026-12-28T10:04:01Z", "step_index": 0, "content": f"id={lid2}"},
            {"type": "GENERIC", "source": "MODEL", "created_at": "2026-12-28T10:04:02Z", "step_index": 1, "content": f"ok {lid2}"},
        ], hist_rows)
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual((by_id[lid]["first"]["runtime"], by_id[lid]["first"]["line"], by_id[lid]["first"]["time"], by_id[lid]["first"]["after_the_act"], [x["line"] for x in by_id[lid]["owner_lines"]]),
                         ("agy", 4, "2026-12-28T10:00:25Z", False, [1, 3]))
        self.assertEqual((by_id[lid2]["first"]["session"], by_id[lid2]["first"]["line"], by_id[lid2]["first"]["time"]),
                         ("agy-system", 1, "2026-12-28T10:04:01Z"))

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
            {"type": "PLANNER_RESPONSE", "created_at": "2026-12-28T10:00:05Z", "step_index": 1, "tool_calls": [{"name": "run_command", "args": {"cmd": "edu-ops alimtalk send"}}]},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:06Z", "step_index": 2, "content": edu_id},
        ])
        cc_p = self.claude_dir / "proj" / "s-corrupt.jsonl"
        cc_p.parent.mkdir(parents=True, exist_ok=True)
        cc_p.write_text("{not json\n" + json.dumps(cc_res("2026-12-28T10:05:00Z", "c1", edu_id)) + "\n", encoding="utf-8")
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
    # spec: specs/ap/effect-trace.md#R6
    def test_claude_subagent_files_searched_and_owner_comes_from_parent(self):
        sms_id, orphan_id, parent_sid, orphan_sid = "sub00001", "sub00002", "parent-sess-1", "orphan-sess-2"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T09:16:50Z", "op": "propose", "id": sms_id, "kind": "sms"},
            {"t": "2026-12-28T09:20:00Z", "op": "result", "id": sms_id, "kind": "sms", "sent": True},
            {"t": "2026-12-28T09:21:00Z", "op": "result", "id": orphan_id, "kind": "sms", "sent": True},
        ])
        self.phone_proposals.write_text(json.dumps({
            sms_id: {"id": sms_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}},
            orphan_id: {"id": orphan_id, "kind": "sms", "payload": {"to": INV_DIGITS, "text": INV_TEXT}},
        }), encoding="utf-8")
        p_parent = self.claude_dir / "proj" / f"{parent_sid}.jsonl"
        write_jsonl(p_parent, [cc_human("2026-12-27T20:00:00Z", f"text {INV_PHONE}")])
        os.utime(p_parent, (1798401600, 1798401600))  # 2026-12-27T20:00:00Z, older than --since
        write_jsonl(self.claude_dir / "proj" / parent_sid / "subagents" / "agent-1.jsonl", [
            cc_human("2026-12-28T09:16:40Z", "sub prompt 010-9999-9999"),
            cc_use("2026-12-28T09:16:48Z", "sa1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T09:16:51Z", "sa1", sms_id),
        ])
        write_jsonl(self.claude_dir / "proj" / orphan_sid / "subagents" / "nested" / "agent-2.jsonl", [
            cc_human("2026-12-28T09:21:00Z", "sub prompt"),
            cc_use("2026-12-28T09:20:55Z", "oa1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T09:20:58Z", "oa1", orphan_id),
        ])
        data = json.loads(self._run("--json").stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual((by_id[sms_id]["session"], [x["line"] for x in by_id[sms_id]["owner_lines"]], by_id[sms_id]["receiver_named_by_owner"]), (parent_sid, [1], "yes"))
        self.assertEqual((by_id[orphan_id]["session"], by_id[orphan_id]["owner_status"], by_id[orphan_id]["owner_lines"], by_id[orphan_id]["receiver_named_by_owner"]),
                         (orphan_sid, "parent_missing", [], "not checked"))
        txt = self._run().stdout
        self.assertIn("messages of a person in that session before that line: not checked (parent session file absent)", txt)

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R6
    # spec: specs/ap/effect-trace.md#R8
    def test_no_id_missing_proposal_and_to_filter_report_not_checked(self):
        self._make_line_db([(None, INV_LINE, "push", INV_TEXT, 1798449500000, "sent")])
        write_jsonl(self.phone_journal, [{"t": "2026-12-28T10:00:00Z", "op": "result", "id": "goneprop", "kind": "sms", "sent": True}])
        write_jsonl(self.claude_dir / "proj" / "s-gone.jsonl", [
            cc_human("2026-12-28T09:59:00Z", "send it"),
            cc_use("2026-12-28T09:59:50Z", "g1", "Bash", {"command": "ph_propose_sms"}),
            cc_res("2026-12-28T09:59:55Z", "g1", "goneprop"),
        ])
        data = json.loads(self._run("--json").stdout)
        by_ch = {e["channel"]: e for e in data["effects"]}
        self.assertEqual((by_ch["line"]["owner_status"], by_ch["line"]["receiver_named_by_owner"]), ("no_id", "not checked"))
        self.assertEqual((by_ch["sms"]["session"], by_ch["sms"]["owner_status"], by_ch["sms"]["receiver_named_by_owner"]),
                         ("s-gone", "found", "not checked"))
        txt = self._run().stdout
        self.assertIn("first in the records: no id to search for", txt)
        self.assertIn("receiver written in one of them (number or address): not checked", txt)
        filtered = json.loads(self._run("--to", INV_PHONE, "--json").stdout)
        self.assertTrue(any("to-filter: 1 row(s) with no known receiver skipped" in u for u in filtered["unavailable"]))

    # spec: specs/ap/effect-trace.md#R5
    def test_claude_queue_operation_never_promoted_or_double_counted(self):
        id_dup, id_q1, id_later = "qop00001", "qop00002", "qop00003"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:05Z", "op": "result", "id": id_dup, "kind": "sms", "sent": True},
            {"t": "2026-12-28T10:01:05Z", "op": "result", "id": id_q1, "kind": "sms", "sent": True},
            {"t": "2026-12-28T10:02:05Z", "op": "result", "id": id_later, "kind": "sms", "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-qdup.jsonl", [
            cc_human("2026-12-28T10:00:00Z", "ok"),
            {"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-12-28T10:00:02Z", "content": "ok"},
            cc_res("2026-12-28T10:00:03Z", "q1", id_dup),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-qpair.jsonl", [
            {"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-12-28T10:01:00Z", "content": "go"},
            {"type": "attachment", "timestamp": "2026-12-28T10:01:01Z", "attachment": {"type": "queued_command", "origin": {"kind": "human"}, "prompt": "go"}},
            cc_res("2026-12-28T10:01:03Z", "q2", id_q1),
        ])
        write_jsonl(self.claude_dir / "proj" / "s-qlater.jsonl", [
            {"type": "queue-operation", "operation": "enqueue", "timestamp": "2026-12-28T10:02:00Z", "content": "later"},
            cc_res("2026-12-28T10:02:02Z", "q3", id_later),
            cc_human("2026-12-28T10:02:10Z", "later"),
        ])
        by_id = {e["id"]: e for e in json.loads(self._run("--json").stdout)["effects"]}
        self.assertEqual([x["line"] for x in by_id[id_dup]["owner_lines"]], [1])
        self.assertEqual([x["line"] for x in by_id[id_q1]["owner_lines"]], [2])
        self.assertEqual((by_id[id_later]["owner_status"], by_id[id_later]["owner_lines"]), ("none_before_call", []))

    # spec: specs/ap/effect-trace.md#R5
    # spec: specs/ap/effect-trace.md#R6
    def test_agy_unreadable_history_or_missing_full_reports_not_checked(self):
        ids = ("agyh0001", "agyh0002", "agyh0003", "agyh0004")
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:05Z", "op": "result", "id": sid, "kind": "sms", "sent": True} for sid in ids
        ])
        # Absent history.jsonl with USER_INPUT -> not_checked, not no_person.
        ld1 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-nohist" / ".system_generated" / "logs"
        write_jsonl(ld1 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "content": "hi"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:02Z", "step_index": 1, "content": ids[0]},
        ])
        j1 = json.loads(self._run("--session", "agy-nohist", "--json").stdout)["effects"][0]
        self.assertEqual((j1["owner_status"], j1["headless"], j1["receiver_named_by_owner"]), ("not_checked", False, "not checked"))
        self.assertNotIn("no person in this session", self._run("--session", "agy-nohist").stdout)
        # Symlinked history.jsonl -> not_checked.
        real_h = self.root / "real-hist.jsonl"
        write_jsonl(real_h, [])
        hist_p = self.agy_home / ".gemini" / "antigravity-cli" / "history.jsonl"
        hist_p.symlink_to(real_h)
        ld2 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-symhist" / ".system_generated" / "logs"
        write_jsonl(ld2 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "content": "hi"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:02Z", "step_index": 1, "content": ids[1]},
        ])
        j2 = json.loads(self._run("--session", "agy-symhist", "--json").stdout)["effects"][0]
        self.assertEqual((j2["owner_status"], j2["headless"]), ("not_checked", False))
        # Readable history.jsonl, truncated USER_INPUT missing from transcript_full.jsonl -> not_checked.
        hist_p.unlink()
        write_jsonl(hist_p, [])
        ld3 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-missfull" / ".system_generated" / "logs"
        write_jsonl(ld3 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "2026-12-28T10:00:00Z", "step_index": 0, "truncated_fields": ["content"], "content": "cut"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:02Z", "step_index": 1, "content": ids[2]},
        ])
        write_jsonl(ld3 / "transcript_full.jsonl", [])
        j3 = json.loads(self._run("--session", "agy-missfull", "--json").stdout)["effects"][0]
        self.assertEqual((j3["owner_status"], j3["headless"]), ("not_checked", False))
        # Readable history.jsonl, USER_INPUT with invalid created_at -> not_checked + unavailable.
        ld4 = self.agy_home / ".gemini" / "antigravity-cli" / "brain" / "agy-badts" / ".system_generated" / "logs"
        write_jsonl(ld4 / "transcript.jsonl", [
            {"type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": "not-a-ts", "step_index": 0, "content": "hi"},
            {"type": "GENERIC", "created_at": "2026-12-28T10:00:02Z", "step_index": 1, "content": ids[3]},
        ])
        d4 = json.loads(self._run("--session", "agy-badts", "--json").stdout)
        self.assertEqual((d4["effects"][0]["owner_status"], d4["effects"][0]["headless"]), ("not_checked", False))
        self.assertTrue(any("invalid timestamp" in u for u in d4["unavailable"]))

    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    def test_unreadable_matched_session_and_invalid_hit_or_owner_timestamps(self):
        id_unr, id_badhit, id_badown = "err00001", "err00002", "err00003"
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:05Z", "op": "result", "id": id_unr, "kind": "sms", "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-unr.jsonl", [cc_res("2026-12-28T10:00:01Z", "u1", id_unr)])
        mod = load_mod("ap_effect_trace_unreadable")
        orig_cc = mod._scan_claude
        def boom(p, sid, *a, **kw):
            if sid == "s-unr":
                raise PermissionError("gone")
            return orig_cc(p, sid, *a, **kw)
        mod._scan_claude = boom
        rc, out_j, _ = self._run_mod(mod, "--json")
        self.assertEqual(rc, 3)
        dj = json.loads(out_j)
        self.assertEqual(dj["stopped"], {"reason": "unreadable", "unread_sessions": 1})
        self.assertTrue(dj["effects"][0]["search_incomplete"])
        rc_t, txt, _ = self._run_mod(mod)
        self.assertEqual(rc_t, 3)
        self.assertIn("not searched to the end", txt)
        self.assertNotIn("no record holds this id", txt)
        # Invalid hit timestamp and invalid human line timestamp.
        write_jsonl(self.phone_journal, [
            {"t": "2026-12-28T10:00:05Z", "op": "result", "id": id_badhit, "kind": "sms", "sent": True},
            {"t": "2026-12-28T10:01:05Z", "op": "result", "id": id_badown, "kind": "sms", "sent": True},
        ])
        write_jsonl(self.claude_dir / "proj" / "s-badhit.jsonl", [cc_res("not-a-ts", "b1", id_badhit)])
        write_jsonl(self.claude_dir / "proj" / "s-badown.jsonl", [
            cc_human("not-a-ts", f"text {INV_PHONE}"),
            cc_res("2026-12-28T10:01:01Z", "b2", id_badown),
        ])
        data = json.loads(self._run("--json").stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual(by_id[id_badhit]["owner_status"], "not_checked")
        self.assertEqual((by_id[id_badown]["owner_status"], by_id[id_badown]["headless"], by_id[id_badown]["receiver_named_by_owner"]),
                         ("not_checked", False, "not checked"))
        unavail = "\n".join(data["unavailable"])
        self.assertIn("hit line L1 skipped (invalid timestamp)", unavail)
        self.assertIn("human line L1 skipped (invalid timestamp)", unavail)
        txt2 = self._run().stdout
        self.assertIn("hit with invalid timestamp skipped", txt2)
        self.assertNotIn("no record holds this id", txt2)
        self.assertNotIn("none before that line", txt2)

    # spec: specs/ap/effect-trace.md#R1
    # spec: specs/ap/effect-trace.md#R3
    # spec: specs/ap/effect-trace.md#R5
    def test_corrupt_nested_types_extreme_sent_at_and_unreadable_agy_accounts(self):
        cid = "nest0001"
        write_jsonl(self.phone_journal, [{"t": "2026-12-28T10:00:05Z", "op": "result", "id": cid, "kind": "sms", "sent": True}])
        write_jsonl(self.claude_dir / "proj" / "s-nest.jsonl", [
            {"type": "attachment", "timestamp": "2026-12-28T10:00:00Z", "attachment": "not-a-dict"},
            {"type": "attachment", "timestamp": "2026-12-28T10:00:00Z", "attachment": {"type": "queued_command", "origin": "human", "prompt": "x"}},
            {"type": "user", "timestamp": "2026-12-28T10:00:00Z", "message": "not-a-dict"},
            {"type": "user", "timestamp": "2026-12-28T10:00:00Z", "origin": "human", "message": {"content": "x"}},
            cc_res("2026-12-28T10:00:02Z", "n1", cid),
        ])
        conn = sqlite3.connect(str(self.line_db))
        conn.execute("CREATE TABLE outbound_messages (send_id TEXT, source_id TEXT, text_preview TEXT, sent_at, state TEXT)")
        conn.executemany("INSERT INTO outbound_messages VALUES (?, ?, ?, ?, ?)", [
            ("line-ok-01", INV_LINE, "hi", 1798449500000, "sent"),
            ("line-inf-01", INV_LINE, "hi", float("inf"), "sent"),
            ("line-big-01", INV_LINE, "hi", 1e20, "sent"),
        ])
        conn.commit(); conn.close()
        res = self._run("--json")
        self.assertEqual(res.returncode, 0, res.stderr)
        data = json.loads(res.stdout)
        by_id = {e["id"]: e for e in data["effects"]}
        self.assertEqual(by_id[cid]["session"], "s-nest")
        self.assertIn("line-ok-01", by_id)
        self.assertNotIn("line-inf-01", by_id); self.assertNotIn("line-big-01", by_id)
        self.assertTrue(any("2 row(s) with invalid sent_at skipped" in u for u in data["unavailable"]))
        # PermissionError on .agy-accounts iterdir() is reported instead of crashing.
        mod = load_mod("ap_effect_trace_acc")
        fake_root = self.root / "fake-root"
        (fake_root / ".agy-accounts").mkdir(parents=True)
        mod.DEF_AGY_ROOT = str(fake_root)
        orig_iterdir = Path.iterdir
        def deny(self_p):
            if self_p == fake_root / ".agy-accounts":
                raise PermissionError("denied")
            return orig_iterdir(self_p)
        unavail = []
        try:
            Path.iterdir = deny
            mod._discover(self.claude_dir, [], 0.0, unavail)
        finally:
            Path.iterdir = orig_iterdir
        self.assertTrue(any("agy-accounts: unreadable (PermissionError)" in u for u in unavail))


if __name__ == "__main__":
    unittest.main()
