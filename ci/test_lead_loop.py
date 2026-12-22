"""Tests of lead-loop and lead-review using fake CLIs on PATH."""
import json, os, stat, subprocess, sys, tempfile, time, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
LOOP, REVIEW = REPO / "content/skills/lead/scripts/lead-loop", REPO / "content/skills/lead/scripts/lead-review"
HEAD, OLD, BASE = "a" * 40, "b" * 40, "c" * 40
FAKE_BODY = """#!/usr/bin/env python3
import json, os, subprocess, sys
cmd, a = os.path.basename(sys.argv[0]), sys.argv[1:]
S = json.loads(open(os.environ['FAKE_STATE']).read())
body = sys.stdin.read() if cmd in ('ap', 'ont') else None
open(os.environ['FAKE_LOG'], 'a').write(json.dumps({'cmd': cmd, 'argv': a, 'extra': body}) + '\\n')
if cmd == 'herdr':
    if S['herdr_rc']: sys.exit(S['herdr_rc'])
    if a[:2] == ['tab', 'list']: print(json.dumps({'result': {'tabs': S['tabs']}}))
    elif a[:2] == ['pane', 'list']: print(json.dumps({'result': {'panes': S['panes']}}))
    elif a[:2] == ['agent', 'list']: print(json.dumps({'result': {'agents': S['agents']}}))
    elif a[:2] == ['tab', 'create']: print(json.dumps({'result': {'root_pane': {'pane_id': 'p-new'}}}))
elif cmd == 'gh':
    if S.get('add_hook'):
        h = S.pop('add_hook'); open(os.environ['FAKE_STATE'], 'w').write(json.dumps(S)); subprocess.run(h, check=True)
    if a[:2] == ['pr', 'view']:
        pr = a[2]
        if 'files' in a: print(json.dumps({'files': [{'path': p} for p in S['files'].get(pr, [])]}))
        else: print(json.dumps(S['pr'].get(pr, {'state': 'OPEN', 'headRefOid': S['head'], 'mergeable': 'MERGEABLE', 'isDraft': False, 'statusCheckRollup': [{'name': 'rust', 'conclusion': 'SUCCESS'}], 'title': 'T', 'body': 'B', 'additions': 1, 'deletions': 0, 'changedFiles': 1, 'headRefName': 'b'})))
elif cmd == 'ap':
    if a[:2] == ['status', '--quota']:
        if S['quota'] is None: sys.exit(1)
        print(json.dumps({'accounts': [{'runtime': k, 'status': 'live', 'windows': [{'remaining_percent': v}]} for k, v in S['quota'].items()]}))
    elif a[:2] == ['review', 'start']: print(json.dumps({'review': {'object_type': 'review', 'native_key': 'rev-1'}}))
    elif a[:2] == ['review', 'close']: print(json.dumps({'closed': True}))
    elif a[:2] == ['merge', 'request']: print(S['merge_req_out']); sys.exit(S['merge_req_rc'])
elif cmd == 'ont':
    q = json.loads(body or '{}'); rows = S['reviews'] if q.get('object_type') == 'review' else S['merges']
    ok = lambda r, w: True if not w else all(ok(r, c) for c in w['all']) if 'all' in w else r.get(w['eq'][0]) == w['eq'][1]
    print(json.dumps({'result': {'objects': [{'id': {'object_type': q.get('object_type'), 'native_key': r['key']}, 'head': {'fields': {k: {'value': v} for k, v in r.items()}}} for r in rows if ok(r, q.get('where'))]}}))
elif cmd == 'git':
    if 'fetch' in a: sys.exit(S['fetch_rc'])
    if 'merge-base' in a: print(S['mb_since'] if a[-1] == S['old'] else S['base']) if '--is-ancestor' not in a else None
    elif 'diff' in a: print(S['diff'], end=''); sys.exit(S['diff_rc'])
    elif 'show' in a: print('Review policy')
elif cmd == 'systemctl' and a[:1] == ['is-active']:
    ok = a[-1] in S['active']; print('active' if ok else 'inactive'); sys.exit(0 if ok else 3)
elif cmd == 'ap-adhoc-run':
    open(os.environ['FAKE_LOG'], 'a').write(json.dumps({'cmd': 'prompt', 'text': open(a[a.index('--prompt-file') + 1]).read()}) + '\\n')
    open(a[a.index('--out') + 1], 'w').write(S['adhoc_out']); sys.exit(S['adhoc_rc'])
"""


class LeadLoopTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.root = Path(self.tmp.name)
        self.bin, self.task = self.root / "bin", self.root / "task"
        self.bin.mkdir(); (self.task / "agy").mkdir(parents=True); (self.task / "reviews").mkdir()
        self.log, self.state, self.policy, self.mem = self.root / "calls.jsonl", self.root / "fake.json", self.root / "policy.json", self.root / "meminfo"
        self.policy.write_text(json.dumps({"quota_routing": {"min_remaining_percent": 2}}))
        self.mem.write_text("MemTotal: 8000000 kB\nMemAvailable: 4000000 kB\n")
        self.cfg = {"head": HEAD, "old": OLD, "base": BASE, "tabs": [], "panes": [], "agents": [], "herdr_rc": 0, "quota": {"agy": 50, "claude": 50},
                    "pr": {}, "files": {}, "reviews": [], "merges": [], "active": [], "diff": "diff --git a/x.py b/x.py\n+ok\n",
                    "diff_rc": 0, "fetch_rc": 0, "mb_since": BASE, "adhoc_out": f"Verdict: accept\n{HEAD}\n\nFine.\n",
                    "adhoc_rc": 0, "merge_req_rc": 0, "merge_req_out": '{"merge":"m1","status":"queued"}', "add_hook": None}
        self._save()
        disp = self.bin / "_fake.py"; disp.write_text(FAKE_BODY); disp.chmod(disp.stat().st_mode | stat.S_IEXEC)
        for name in ("herdr", "gh", "ap", "ont", "git", "systemd-run", "systemctl", "ap-adhoc-run"):
            (self.bin / name).symlink_to(disp)

    def tearDown(self): self.tmp.cleanup()
    def _save(self): self.state.write_text(json.dumps(self.cfg))
    def _calls(self, cmd=None):
        rows = [json.loads(x) for x in self.log.read_text().splitlines() if x.strip()] if self.log.exists() else []
        return [r for r in rows if cmd is None or r["cmd"] == cmd]
    def _run(self, script, args, extra=None):
        env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FAKE_STATE": str(self.state), "FAKE_LOG": str(self.log),
               "AP_POLICY": str(self.policy), "LEAD_MEMINFO": str(self.mem), "HERDR_WORKSPACE_ID": "w1", "LEAD_SESSION": "sess-1", "ONT_ROLE": "lead", **(extra or {})}
        return subprocess.run([sys.executable, str(script), *args], cwd=self.task, env=env, text=True, capture_output=True, timeout=30)
    def _put(self, key, text, age=70):
        p = self.task / "agy" / f"{key}.result.md"; p.write_text(text); t = time.time() - age; os.utime(p, (t, t))
    def _items(self): return json.loads((self.task / "loop/items.json").read_text())
    def _set_items(self, rows): (self.task / "loop").mkdir(exist_ok=True); (self.task / "loop/items.json").write_text(json.dumps(rows))

    def test_01_kill_idempotence(self):
        b = self.task / "b.md"; b.write_text("Do work.")
        row = {"key": "w1", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "n": 1, "label": "w1-1", "pane": None, "launch_prompt": str(b)}
        self._set_items([row]); self.assertEqual(self._run(LOOP, ["pass"]).returncode, 0)
        self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 1)
        self.log.unlink(); self.cfg.update({"tabs": [{"tab_id": "t1", "label": "w1-1"}], "panes": [{"pane_id": "p1", "tab_id": "t1"}], "agents": [{"pane_id": "p1", "agent_status": "working"}]}); self._save()
        self._set_items([row]); self._run(LOOP, ["pass"])
        self.assertEqual(self._items()[0]["pane"], "p1"); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 0)
        self.log.unlink(); self.cfg["agents"] = []; self._save(); self._set_items([row]); self._run(LOOP, ["pass"])
        self.assertTrue(any(c["argv"][:2] == ["tab", "close"] for c in self._calls("herdr")))
        self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 1)
        self.log.unlink(); self._put("r1", "STATUS: green\n#10\n"); self.cfg["active"] = [f"lead-review-10-{HEAD[:8]}"]; self._save()
        self._set_items([{"key": "r1", "kind": "work", "pr": "10", "intent": "i1", "goal": str(b), "model": "m", "author": "google"}])
        self._run(LOOP, ["pass"]); self.assertEqual(len(self._calls("systemd-run")), 0)

    def test_02_review_rejects_bad_inputs_and_outputs(self):
        g = self.task / "g.md"; g.write_text("Goal.")
        args = ["10", "--intent", "i1", "--goal-file", str(g), "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(self.task), "--dir", str(self.task)]
        for patch, started in [({"diff": ""}, False), ({"diff_rc": 1}, False), ({"fetch_rc": 1}, False), ({"adhoc_out": f"> Verdict: accept\n{HEAD}\n"}, True), ({"adhoc_out": f"Verdict: accept\n{'d'*40}\n"}, True), ({"adhoc_rc": 1}, True)]:
            self.log.unlink(missing_ok=True); self.cfg.update({"diff": "diff --git a/x b/x\n+1\n", "diff_rc": 0, "fetch_rc": 0, "adhoc_out": f"Verdict: accept\n{HEAD}\n\nok\n", "adhoc_rc": 0, **patch}); self._save()
            self.assertEqual(self._run(REVIEW, args).returncode, 2, patch)
            self.assertEqual(any(c["argv"][:2] == ["review", "start"] for c in self._calls("ap")), started, patch)
            if started: self.assertTrue(any(c["argv"][:2] == ["review", "close"] and '"abandoned"' in (c["extra"] or "") for c in self._calls("ap")), patch)

    def test_03_rereview_findings_and_main_merge_full_diff(self):
        g = self.task / "g.md"; g.write_text("Goal."); rep = self.task / "old.md"; rep.write_text(f"Verdict: repair\n{OLD}\n\nFix bug at foo.py:12.\n")
        self.cfg["reviews"] = [{"key": "rev0", "head": OLD, "verdict": "repair", "report": str(rep), "closed_at": "2026-12-22T10:00:00Z"}]
        for mb, src in [(BASE, OLD), ("e" * 40, BASE)]:
            self.log.unlink(missing_ok=True); self.cfg["mb_since"] = mb; self._save()
            r = self._run(REVIEW, ["10", "--intent", "i1", "--goal-file", str(g), "--since", OLD, "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(self.task), "--dir", str(self.task)])
            self.assertEqual(r.returncode, 0, r.stderr)
            self.assertEqual(next(c["argv"][-2:] for c in self._calls("git") if "diff" in c["argv"]), [src, HEAD])
            self.assertIn("Fix bug at foo.py:12.", self._calls("prompt")[0]["text"])

    def test_04_oversized_file_split_lossless(self):
        g = self.task / "g.md"; g.write_text("Goal."); lines = ["diff --git a/big.py b/big.py"] + [f"+line_{i:03d}_payload_text" for i in range(25)]
        self.cfg["diff"] = "\n".join(lines) + "\n"; self._save()
        r = self._run(REVIEW, ["10", "--intent", "i1", "--goal-file", str(g), "--part", "180", "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(self.task), "--dir", str(self.task)])
        self.assertEqual(r.returncode, 0, r.stderr); prompts = [c["text"] for c in self._calls("prompt")]
        self.assertGreaterEqual(len(prompts), 3); self.assertTrue(all("diff --git a/big.py b/big.py" in p for p in prompts))
        self.assertTrue(all(ln in "\n".join(prompts) for ln in lines))

    def test_05_one_asks_another_lands(self):
        self._put("a", "STATUS: red\nfail\n"); self._put("b", "STATUS: green\n#11\n"); self._put("c", "STATUS: green\n#12\n", age=10)
        self.cfg["reviews"] = [{"key": "revb", "head": HEAD, "pull_request": 11, "status": "closed", "verdict": "accept"}]; self._save()
        self._set_items([{"key": k, "kind": "work", "pr": pr, "model": "m", "author": "google", "repo": "o/r"} for k, pr in [("a", "10"), ("b", "11"), ("c", "12")]])
        self._run(LOOP, ["pass"]); by_k = {i["key"]: i for i in self._items()}; reqs = [c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]
        self.assertTrue(by_k["a"].get("asked")); self.assertEqual(len(reqs), 1); self.assertIn('"pull_request": 11', reqs[0]["extra"])

    def test_06_herdr_silent_skips_panes_and_lands(self):
        b = self.task / "b.md"; b.write_text("Work."); self._put("b", "STATUS: green\n#11\n")
        self.cfg.update({"herdr_rc": 1, "reviews": [{"key": "revb", "head": HEAD, "pull_request": 11, "status": "closed", "verdict": "accept"}]}); self._save()
        self._set_items([{"key": "a", "kind": "work", "brief": str(b), "model": "m", "author": "google"}, {"key": "b", "kind": "work", "pr": "11", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"])
        self.assertFalse(any(c["argv"][:2] in (["tab", "create"], ["pane", "run"]) for c in self._calls("herdr")))
        self.assertTrue(any(c["argv"][:2] == ["merge", "request"] for c in self._calls("ap")))

    def test_07_dead_review_retry_round_cap_and_quota_wait(self):
        g = self.task / "g.md"; g.write_text("Goal."); self._put("r", "STATUS: green\n#10\n")
        self.cfg["reviews"] = [{"key": "rev1", "head": HEAD, "pull_request": 10, "status": "running", "session": "sess-1"}]; self._save()
        base = {"key": "r", "kind": "work", "pr": "10", "intent": "i1", "goal": str(g), "model": "m", "author": "google", "repo": "o/r"}
        self._set_items([{**base, "review_head": HEAD, "review_tries": 1}]); self._run(LOOP, ["pass"])
        self.assertTrue(any(c["argv"][:2] == ["review", "close"] and '"abandoned"' in (c["extra"] or "") for c in self._calls("ap")))
        self.assertEqual(len(self._calls("systemd-run")), 1)
        self.log.unlink(); self.cfg["reviews"] = []; self._save(); self._run(LOOP, ["pass"])
        self.assertTrue(self._items()[0].get("asked")); self.assertEqual(len(self._calls("systemd-run")), 0)
        self.log.unlink(); (self.task / "loop" / f"rev-10-{HEAD[:8]}.json").write_text(json.dumps({"code": "review_round_cap"}))
        self._set_items([{**base, "review_head": HEAD, "review_tries": 1}]); self._run(LOOP, ["pass"])
        self.assertIn("review_round_cap", self._items()[0].get("asked", "")); self.assertEqual(len(self._calls("systemd-run")), 0)
        self.cfg["quota"] = {"agy": 0, "claude": 0}; self._save(); self._set_items([base])
        self._run(LOOP, ["pass"], {"LEAD_NOW": "1000"}); self.assertFalse(json.loads((self.task / "loop/meta.json").read_text()).get("quota_asked"))
        self._run(LOOP, ["pass"], {"LEAD_NOW": "2300"}); self.assertTrue(json.loads((self.task / "loop/meta.json").read_text()).get("quota_asked"))
        self._run(LOOP, ["pass"], {"LEAD_NOW": "3000"}); self.assertEqual((self.task / "loop/loop.log").read_text().count("quota below the floor"), 1)

    def test_08_needs_approval_and_held_ask_never_approve(self):
        self._put("a", "STATUS: green\n#10\n"); self._put("b", "STATUS: green\n#11\n")
        self.cfg["reviews"] = [{"key": f"r{p}", "head": HEAD, "pull_request": p, "status": "closed", "verdict": "accept"} for p in (10, 11)]
        self.cfg["merges"] = [{"key": "m1", "head": HEAD, "pull_request": 10, "status": "closed", "outcome": "needs_approval", "detail": ""}, {"key": "m2", "head": HEAD, "pull_request": 11, "status": "closed", "outcome": "held", "detail": "hold"}]
        self._save(); self._set_items([{"key": k, "kind": "work", "pr": pr, "model": "m", "author": "google", "repo": "o/r"} for k, pr in [("a", "10"), ("b", "11")]])
        self._run(LOOP, ["pass"]); by_k = {i["key"]: i for i in self._items()}
        self.assertIn("needs_approval", by_k["a"].get("asked", "")); self.assertIn("held", by_k["b"].get("asked", ""))
        self.assertFalse(any(c["argv"][:2] == ["merge", "approve"] for c in self._calls("ap")))

    def test_09_add_during_pass_survives(self):
        b = self.task / "b.md"; b.write_text("Added mid-pass."); self._put("a", "STATUS: green\n#10\n")
        self.cfg["reviews"] = [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "accept"}]
        self.cfg["add_hook"] = [sys.executable, str(LOOP), "add", "mid", "--dir", str(self.task), "--kind", "text", "--brief", str(b), "--model", "m", "--author", "google"]
        self._save(); self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"]); self.assertEqual({i["key"] for i in self._items()}, {"a", "mid"})

    def test_10_floor_binds_workers_not_reviews_and_host_guards(self):
        b = self.task / "b.md"; b.write_text("Study."); self._put("rev", "STATUS: green\n#10\n")
        self.cfg.update({"quota": {"agy": 5, "claude": 5}, "files": {"10": ["crates/ap/src/x.rs"]}}); self._save()
        self._set_items([{"key": "rev", "kind": "work", "pr": "10", "intent": "i1", "goal": str(b), "model": "m", "author": "google", "repo": "o/r"}, {"key": "study", "kind": "text", "brief": str(b), "model": "m", "author": "google"}])
        self._run(LOOP, ["pass", "--floor", "15"]); sd = self._calls("systemd-run")
        self.assertEqual(len(sd), 1); self.assertIn("opus", sd[0]["argv"])
        self.assertFalse(any(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")))
        self.cfg["quota"] = {"agy": 50, "claude": 50}; self._save(); self.mem.write_text("MemTotal: 8000000 kB\nMemAvailable: 1000000 kB\n"); self.log.unlink()
        self._set_items([{"key": "study", "kind": "text", "brief": str(b), "model": "m", "author": "google"}]); self._run(LOOP, ["pass", "--floor", "15"])
        self.assertFalse(any(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")))
        self.mem.write_text("MemTotal: 8000000 kB\nMemAvailable: 4000000 kB\n"); self.cfg["agents"] = [{"pane_id": f"p{i}", "agent_status": "working"} for i in range(8)]; self._save()
        self._run(LOOP, ["pass", "--floor", "15"]); self.assertFalse(any(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")))


if __name__ == "__main__":
    unittest.main()
