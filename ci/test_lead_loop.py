"""Tests of lead-loop and lead-review using fake CLIs on PATH."""
import fcntl, json, os, stat, subprocess, sys, tempfile, time, unittest
from pathlib import Path
REPO = Path(__file__).resolve().parent.parent
LOOP, REVIEW = REPO / "content/skills/lead/scripts/lead-loop", REPO / "content/skills/lead/scripts/lead-review"
HEAD, OLD, BASE = "a" * 40, "b" * 40, "c" * 40
FAKE_BODY = """#!/usr/bin/env python3
import json, os, subprocess, sys
cmd, a = os.path.basename(sys.argv[0]), sys.argv[1:]; S = json.loads(open(os.environ['FAKE_STATE']).read())
body = sys.stdin.read() if cmd in ('ap', 'ont') else None
open(os.environ['FAKE_LOG'], 'a').write(json.dumps({'cmd': cmd, 'argv': a, 'extra': body}) + '\\n')
if cmd == 'herdr':
    if S['herdr_rc']: sys.exit(S['herdr_rc'])
    if a[:2] == ['tab', 'close']:
        if S.get('close_rc'): sys.exit(S['close_rc'])
        if not S.get('close_sticky'): S['tabs'] = [t for t in S['tabs'] if t['tab_id'] != a[2]]; open(os.environ['FAKE_STATE'], 'w').write(json.dumps(S))
    elif a[:2] == ['tab', 'create'] and S.get('create_rc'): sys.exit(S['create_rc'])
    else:
        m = {('tab','list'): {'tabs': S['tabs']}, ('pane','list'): {'panes': S['panes']}, ('agent','list'): {'agents': S['agents']}, ('tab','create'): {'root_pane': {'pane_id': 'p-new'}}}
        if tuple(a[:2]) in m: print(json.dumps({'result': m[tuple(a[:2])]}))
elif cmd == 'gh':
    if S.get('add_hook'): h = S.pop('add_hook'); open(os.environ['FAKE_STATE'], 'w').write(json.dumps(S)); subprocess.run(h, check=True)
    if S.get('gh_rc'): sys.exit(S['gh_rc'])
    if a[:2] == ['pr', 'view']:
        pr = a[2]; print(json.dumps({'files': [{'path': p} for p in S['files'].get(pr, [])]} if 'files' in a else S['pr'].get(pr, {'state': 'OPEN', 'headRefOid': S['head'], 'mergeable': 'MERGEABLE', 'isDraft': False, 'statusCheckRollup': [{'name': 'rust', 'conclusion': 'SUCCESS'}], 'title': 'T', 'body': 'B', 'additions': 1, 'deletions': 0, 'changedFiles': 1, 'headRefName': 'b'})))
elif cmd == 'ap':
    if a[:2] == ['status', '--quota']: sys.exit(1) if S['quota'] is None else print(json.dumps({'accounts': [{'runtime': k, 'status': 'live', 'windows': [{'remaining_percent': v}]} for k, v in S['quota'].items()]}))
    elif a[:2] == ['review', 'start']: print(json.dumps({'review': {'object_type': 'review', 'native_key': 'rev-1'}}))
    elif a[:2] == ['review', 'close']: print(json.dumps({'closed': True}))
    elif a[:2] == ['merge', 'request']: print(S['merge_req_out']); sys.exit(S['merge_req_rc'])
elif cmd == 'ont':
    if S.get('ont_rc'): sys.exit(S['ont_rc'])
    q = json.loads(body or '{}'); rows = S['reviews'] if q.get('object_type') == 'review' else S['merges']
    ok = lambda r, w: True if not w else all(ok(r, c) for c in w['all']) if 'all' in w else r.get(w['eq'][0]) == w['eq'][1]
    print(json.dumps({'result': {'objects': [{'id': {'object_type': q.get('object_type'), 'native_key': r['key']}, 'head': {'fields': {k: {'value': v} for k, v in r.items()}}} for r in rows if ok(r, q.get('where'))]}}))
elif cmd == 'git':
    if S.get('real_git'):
        if 'fetch' in a: sys.exit(S['fetch_rc'])
        r = subprocess.run([S['real_git'], *a])
        sys.exit(r.returncode)
    if 'fetch' in a: sys.exit(S['fetch_rc'])
    elif 'merge-base' in a and '--is-ancestor' not in a: print(S['mb_since'] if a[-1] == S['old'] else S['base'])
    elif 'diff' in a and '--diff-filter=D' in a: print(S.get('deleted', ''), end='')
    elif 'diff' in a: print(S['diff'], end=''); sys.exit(S['diff_rc'])
    elif 'show' in a: print('Review policy')
elif cmd == 'systemctl' and a[:1] == ['is-active']: ok = a[-1] in S['active']; print('active' if ok else 'inactive'); sys.exit(0 if ok else 3)
elif cmd == 'systemctl' and a[:1] == ['list-units']:
    for u in S['active']:
        if u.startswith('lead-review-'): print(f'{u}.service loaded active running lead review')
elif cmd == 'pgrep':
    lines = S.get('pgrep', [])
    if lines: print('\\n'.join(lines))
    else: sys.exit(1)
elif cmd == 'ap-adhoc-run':
    open(os.environ['FAKE_LOG'], 'a').write(json.dumps({'cmd': 'prompt', 'text': open(a[a.index('--prompt-file') + 1]).read()}) + '\\n')
    open(a[a.index('--out') + 1], 'w').write(S['adhoc_out']); sys.exit(S['adhoc_rc'])
"""
class LeadLoopTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.root = Path(self.tmp.name); self.bin, self.task = self.root / "bin", self.root / "task"
        self.bin.mkdir(); (self.task / "agy").mkdir(parents=True); (self.task / "reviews").mkdir()
        self.log, self.state, self.policy, self.mem, self.rlock = self.root / "calls.jsonl", self.root / "fake.json", self.root / "policy.json", self.root / "meminfo", self.root / "review.lock"
        self.policy.write_text(json.dumps({"quota_routing": {"min_remaining_percent": 2}})); self.mem.write_text("MemAvailable: 4000000 kB\n")
        self.cfg = {"head": HEAD, "old": OLD, "base": BASE, "tabs": [], "panes": [], "agents": [], "herdr_rc": 0, "quota": {"agy": 50, "claude": 50},
                    "pr": {}, "files": {}, "reviews": [], "merges": [], "active": [], "pgrep": [], "diff": "diff --git a/x.py b/x.py\n+ok\n",
                    "diff_rc": 0, "fetch_rc": 0, "mb_since": BASE, "adhoc_out": f"Verdict: accept\n{HEAD}\n\nFine.\n", "adhoc_rc": 0, "merge_req_rc": 0, "merge_req_out": '{"merge":"m1","status":"queued"}', "add_hook": None}
        self._save(); disp = self.bin / "_fake.py"; disp.write_text(FAKE_BODY); disp.chmod(disp.stat().st_mode | stat.S_IEXEC)
        for name in ("herdr", "gh", "ap", "ont", "git", "systemd-run", "systemctl", "ap-adhoc-run", "pgrep"): (self.bin / name).symlink_to(disp)
    def tearDown(self): self.tmp.cleanup()
    def _save(self): self.state.write_text(json.dumps(self.cfg))
    def _calls(self, cmd=None): return [r for r in ([json.loads(x) for x in self.log.read_text().splitlines() if x.strip()] if self.log.exists() else []) if cmd is None or r["cmd"] == cmd]
    def _run(self, script, args, extra=None):
        env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FAKE_STATE": str(self.state), "FAKE_LOG": str(self.log), "AP_POLICY": str(self.policy), "LEAD_MEMINFO": str(self.mem), "LEAD_REVIEW_LOCK": str(self.rlock), "HERDR_WORKSPACE_ID": "w1", "LEAD_SESSION": "sess-1", "ONT_ROLE": "lead", **(extra or {})}
        return subprocess.run([sys.executable, str(script), *args], cwd=self.task, env=env, text=True, capture_output=True, timeout=30)
    def _put(self, key, text, age=70): p = self.task / "agy" / f"{key}.result.md"; p.write_text(text); t = time.time() - age; os.utime(p, (t, t))
    def _items(self): return json.loads((self.task / "loop/items.json").read_text())
    def _set_items(self, rows): (self.task / "loop").mkdir(exist_ok=True); (self.task / "loop/items.json").write_text(json.dumps(rows))
    def _rargs(self, g, *extra): return ["10", "--intent", "i1", "--goal-file", str(g), "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(self.task), "--dir", str(self.task), *extra]
    def _init_repo(self):
        """Create a real local git repository with an origin/main ref for diff and overlap tests."""
        rdir = self.root / "repo"; rdir.mkdir()
        git = "/usr/bin/git"
        g = lambda *a: subprocess.run([git, "-C", str(rdir), *a], check=True, text=True, capture_output=True).stdout.strip()
        g("init", "-b", "main"); g("config", "user.email", "t@e"); g("config", "user.name", "T")
        return rdir, git, g
    def test_01_kill_idempotence(self):
        b = self.task / "b.md"; b.write_text("Do work.")
        row = {"key": "w1", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "n": 1, "label": "w1-1", "pane": None, "launch_prompt": str(b)}
        self._set_items([row]); self.assertEqual(self._run(LOOP, ["pass"]).returncode, 0); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 1)
        self.log.unlink(); self.cfg.update({"tabs": [{"tab_id": "t1", "label": "w1-1"}], "panes": [{"pane_id": "p1", "tab_id": "t1"}], "agents": [{"pane_id": "p1", "agent_status": "working"}]}); self._save()
        self._set_items([row]); self._run(LOOP, ["pass"]); self.assertEqual(self._items()[0]["pane"], "p1"); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 0)
        self.log.unlink(); self.cfg["agents"] = []; self._save(); self._set_items([row]); self._run(LOOP, ["pass"])
        self.assertTrue(any(c["argv"][:2] == ["tab", "close"] for c in self._calls("herdr"))); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 1)
        self.log.unlink(); self._put("r1", "STATUS: green\n#10\n"); self.cfg["active"] = [f"lead-review-10-{HEAD[:8]}"]; self._save()
        self._set_items([{"key": "r1", "kind": "work", "pr": "10", "intent": "i1", "goal": str(b), "model": "m", "author": "google"}]); self._run(LOOP, ["pass"]); self.assertEqual(len(self._calls("systemd-run")), 0)
    def test_02_review_rejects_bad_inputs_and_outputs(self):
        g = self.task / "g.md"; g.write_text("Goal.")
        for patch, started in [({"diff": ""}, False), ({"diff_rc": 1}, False), ({"fetch_rc": 1}, False), ({"adhoc_out": f"> Verdict: accept\n{HEAD}\n"}, True), ({"adhoc_out": f"Verdict: accept\n{'d'*40}\n"}, True), ({"adhoc_rc": 1}, True)]:
            self.log.unlink(missing_ok=True); self.cfg.update({"diff": "diff --git a/x b/x\n+1\n", "diff_rc": 0, "fetch_rc": 0, "adhoc_out": f"Verdict: accept\n{HEAD}\n\nok\n", "adhoc_rc": 0, **patch}); self._save()
            self.assertEqual(self._run(REVIEW, self._rargs(g)).returncode, 2, patch); self.assertEqual(any(c["argv"][:2] == ["review", "start"] for c in self._calls("ap")), started, patch)
            if started: self.assertTrue(any(c["argv"][:2] == ["review", "close"] and '"abandoned"' in (c["extra"] or "") for c in self._calls("ap")), patch)
    def test_03_rereview_findings_and_main_merge_full_diff(self):
        g = self.task / "g.md"; g.write_text("Goal."); rep = self.task / "old.md"; rep.write_text(f"Verdict: repair\n{OLD}\n\nFix bug at foo.py:12.\n")
        self.cfg["reviews"] = [{"key": "rev0", "head": OLD, "verdict": "repair", "report": str(rep), "closed_at": "2026-12-22T10:00:00Z"}]
        for mb, src in [(BASE, OLD), ("e" * 40, BASE)]:
            self.log.unlink(missing_ok=True); self.cfg["mb_since"] = mb; self._save()
            r = self._run(REVIEW, self._rargs(g, "--since", OLD))
            self.assertEqual(r.returncode, 0, r.stderr); self.assertEqual(next(c["argv"][-2:] for c in self._calls("git") if "diff" in c["argv"]), [src, HEAD]); self.assertIn("Fix bug at foo.py:12.", self._calls("prompt")[0]["text"])
        self.cfg["reviews"] = []; self._save(); self.assertEqual(self._run(REVIEW, self._rargs(g, "--since", OLD)).returncode, 2)
    def test_04_oversized_file_split_lossless(self):
        g = self.task / "g.md"; g.write_text("Goal."); lines = ["diff --git a/big.py b/big.py"] + [f"+line_{i:03d}_payload_text" for i in range(25)]
        self.cfg["diff"] = "\n".join(lines) + "\n"; self._save(); r = self._run(REVIEW, self._rargs(g, "--part", "180"))
        self.assertEqual(r.returncode, 0, r.stderr); prompts = [c["text"] for c in self._calls("prompt")]
        self.assertGreaterEqual(len(prompts), 3); self.assertTrue(all("diff --git a/big.py b/big.py" in p for p in prompts)); self.assertTrue(all(ln in "\n".join(prompts) for ln in lines))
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
        self._run(LOOP, ["pass"]); self.assertFalse(any(c["argv"][:2] in (["tab", "create"], ["pane", "run"]) for c in self._calls("herdr"))); self.assertTrue(any(c["argv"][:2] == ["merge", "request"] for c in self._calls("ap")))
    def test_07_dead_review_retry_round_cap_and_quota_wait(self):
        g = self.task / "g.md"; g.write_text("Goal."); self._put("r", "STATUS: green\n#10\n")
        self.cfg["reviews"] = [{"key": "rev1", "head": HEAD, "pull_request": 10, "status": "running", "session": "sess-1"}]; self._save()
        base = {"key": "r", "kind": "work", "pr": "10", "intent": "i1", "goal": str(g), "model": "m", "author": "google", "repo": "o/r"}
        self._set_items([{**base, "review_head": HEAD, "review_tries": 1}]); self._run(LOOP, ["pass"])
        self.assertTrue(any(c["argv"][:2] == ["review", "close"] and '"abandoned"' in (c["extra"] or "") for c in self._calls("ap"))); self.assertEqual(len(self._calls("systemd-run")), 1)
        self.log.unlink(); self.cfg["reviews"] = []; self._save(); self._run(LOOP, ["pass"]); self.assertTrue(self._items()[0].get("asked")); self.assertEqual(len(self._calls("systemd-run")), 0)
        self.log.unlink(); (self.task / "loop" / f"rev-10-{HEAD[:8]}.json").write_text(json.dumps({"code": "review_round_cap"}))
        self._set_items([{**base, "review_head": HEAD, "review_tries": 1}]); self._run(LOOP, ["pass"]); self.assertIn("review_round_cap", self._items()[0].get("asked", "")); self.assertEqual(len(self._calls("systemd-run")), 0)
        t0 = int(time.time()); self.cfg["quota"] = {"agy": 0, "claude": 0}; self._save(); self._set_items([base])
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0)}); self.assertFalse(json.loads((self.task / "loop/meta.json").read_text()).get("quota_asked"))
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 1300)}); self.assertTrue(json.loads((self.task / "loop/meta.json").read_text()).get("quota_asked"))
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 2000)}); self.assertEqual((self.task / "loop/loop.log").read_text().count("quota below the floor"), 1)
    def test_08_needs_approval_and_held_ask_never_approve(self):
        self._put("a", "STATUS: green\n#10\n"); self._put("b", "STATUS: green\n#11\n")
        self.cfg["reviews"] = [{"key": f"r{p}", "head": HEAD, "pull_request": p, "status": "closed", "verdict": "accept"} for p in (10, 11)]
        self.cfg["merges"] = [{"key": "m1", "head": HEAD, "pull_request": 10, "status": "closed", "outcome": "needs_approval", "detail": ""}, {"key": "m2", "head": HEAD, "pull_request": 11, "status": "closed", "outcome": "held", "detail": "hold"}]
        self._save(); self._set_items([{"key": k, "kind": "work", "pr": pr, "model": "m", "author": "google", "repo": "o/r"} for k, pr in [("a", "10"), ("b", "11")]])
        self._run(LOOP, ["pass"]); by_k = {i["key"]: i for i in self._items()}
        self.assertIn("needs_approval", by_k["a"].get("asked", "")); self.assertIn("held", by_k["b"].get("asked", "")); self.assertFalse(any(c["argv"][:2] == ["merge", "approve"] for c in self._calls("ap")))
    def test_09_add_during_pass_survives(self):
        b = self.task / "b.md"; b.write_text("Added mid-pass."); self._put("a", "STATUS: green\n#10\n")
        self.cfg["reviews"] = [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "accept"}]
        self.cfg["add_hook"] = [sys.executable, str(LOOP), "add", "mid", "--dir", str(self.task), "--kind", "text", "--brief", str(b), "--model", "m", "--author", "google"]
        self._save(); self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"]); self.assertEqual({i["key"] for i in self._items()}, {"a", "mid"})
    def test_10_floor_binds_workers_not_reviews_and_host_guards(self):
        b = self.task / "b.md"; b.write_text("Study."); self._put("rev", "STATUS: green\n#10\n"); self._put("doc", "STATUS: green\n#11\n")
        self.cfg.update({"quota": {"agy": 5, "claude": 5}, "files": {"10": ["crates/ap/src/x.rs"], "11": ["docs/a.md"]}}); self._save()
        self._set_items([{"key": "rev", "kind": "work", "pr": "10", "intent": "i1", "goal": str(b), "model": "m", "author": "google", "repo": "o/r"},
                         {"key": "doc", "kind": "work", "pr": "11", "intent": "i1", "goal": str(b), "model": "m", "author": "google", "repo": "o/r2"},
                         {"key": "study", "kind": "text", "brief": str(b), "model": "m", "author": "google"}])
        self._run(LOOP, ["pass", "--floor", "15"]); sd = self._calls("systemd-run")
        self.assertEqual(len(sd), 1); self.assertIn("opus", sd[0]["argv"]); self.assertFalse(any(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")))
        self.log.unlink(); self.cfg["active"] = [f"lead-review-10-{HEAD[:8]}"]; self._save()
        self._run(LOOP, ["pass", "--floor", "15"]); self.assertEqual(len(self._calls("systemd-run")), 0)
        self.log.unlink(); self.cfg.update({"active": [], "reviews": [{"key": "r10", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "accept"}]}); self._save()
        self._run(LOOP, ["pass", "--floor", "15"]); sd = self._calls("systemd-run")
        self.assertEqual(len(sd), 1); self.assertIn("sonnet", sd[0]["argv"])
        self.cfg.update({"quota": {"agy": 50, "claude": 50}, "reviews": []}); self._save(); self.mem.write_text("MemAvailable: 1000000 kB\n"); self.log.unlink()
        self._set_items([{"key": "study", "kind": "text", "brief": str(b), "model": "m", "author": "google"}]); self._run(LOOP, ["pass", "--floor", "15"]); self.assertFalse(any(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")))
        self.mem.write_text("MemAvailable: 4000000 kB\n"); self.cfg["agents"] = [{"pane_id": f"p{i}", "agent_status": "working"} for i in range(8)]; self._save()
        self._run(LOOP, ["pass", "--floor", "15"]); self.assertFalse(any(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")))
    def test_11_close_failure_blocks_second_worker(self):
        b = self.task / "b.md"; b.write_text("Work."); self._put("k", "STATUS: green\n#10\n")
        self.cfg.update({"tabs": [{"tab_id": "t1", "label": "k-1"}], "panes": [{"pane_id": "p1", "tab_id": "t1"}], "agents": [{"pane_id": "p1", "agent_status": "working"}], "reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(b)}], "close_rc": 1}); self._save()
        self._set_items([{"key": "k", "kind": "work", "brief": str(b), "model": "m", "author": "google", "n": 1, "label": "k-1", "pane": "p1", "pr": "10", "repo": "o/r"}])
        self._run(LOOP, ["pass"]); it = self._items()[0]; self.assertEqual((it["pane"], it["label"]), ("p1", "k-1")); self.assertTrue(it.get("order"))
        self.log.unlink(); self._run(LOOP, ["pass"]); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 0); self.assertEqual(self._items()[0]["label"], "k-1")
        self.log.unlink(); self.cfg.update({"close_rc": 0, "close_sticky": True}); self._save(); self._run(LOOP, ["pass"]); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 0)
        self.log.unlink(); self.cfg["close_sticky"] = False; self._save(); self._run(LOOP, ["pass"]); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 1)
        self.log.unlink(); self.cfg.update({"tabs": [{"tab_id": "t2", "label": "k-1"}], "panes": [{"pane_id": "p2", "tab_id": "t2"}], "agents": [], "close_rc": 1}); self._save(); (self.task / "agy/k.result.md").unlink(missing_ok=True)
        self._set_items([{"key": "k", "kind": "work", "brief": str(b), "model": "m", "author": "google", "n": 1, "label": "k-1", "pane": None, "launch_prompt": str(b)}]); self._run(LOOP, ["pass"]); self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 0)
    def test_12_silent_stops_end_in_ask(self):
        b = self.task / "b.md"; b.write_text("Work."); t0 = int(time.time()); base = {"key": "k", "kind": "work", "brief": str(b), "model": "m", "author": "google", "pr": "10", "repo": "o/r"}
        self.cfg["create_rc"] = 1; self._save(); self._set_items([{**base, "pr": None}])
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0)}); self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 1300)}); self.assertTrue(self._items()[0].get("asked"))
        self.cfg["create_rc"] = 0; self._put("k", "STATUS: green\n#10\n")
        for patch, item in [({"reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(b)}]}, {**base, "repaired_head": HEAD}),
                            ({"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "FAILURE"}]}}}, {**base, "red_told": HEAD}),
                            ({"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "CANCELLED"}]}}}, base),
                            ({"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "TIMED_OUT"}]}}}, base)]:
            self.cfg.update({"pr": {}, "reviews": [], "gh_rc": 0, "ont_rc": 0, **patch}); self._save(); self._set_items([item]); self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0)}); self.assertTrue(self._items()[0].get("asked"), patch)
        for fail_k in ("gh_rc", "ont_rc"):
            self.cfg.update({"pr": {}, "reviews": [], "gh_rc": 0, "ont_rc": 0, fail_k: 1}); self._save(); self._set_items([base])
            self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0)}); self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 1300)}); self.assertTrue(self._items()[0].get("asked"), fail_k)
    def test_13_default_start_sets_nonempty_session(self):
        env = {k: v for k, v in os.environ.items() if k != "LEAD_SESSION"}; env.update({"PATH": f"{self.bin}:{os.environ['PATH']}", "FAKE_STATE": str(self.state), "FAKE_LOG": str(self.log), "LEAD_REPO": "o/r", "LEAD_CLONE": "/tmp/c"})
        self.assertEqual(subprocess.run([sys.executable, str(LOOP), "start", "--dir", str(self.task)], cwd=self.task, env=env, text=True, capture_output=True, timeout=30).returncode, 0)
        sd = self._calls("systemd-run")[0]["argv"]; self.assertIn("LEAD_SESSION=lead-loop", sd); self.assertIn("LEAD_REPO=o/r", sd); self.assertIn("LEAD_CLONE=/tmp/c", sd)
        self.log.unlink(); self._put("a", "STATUS: green\n#10\n"); self.cfg["reviews"] = [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "accept"}]; self._save()
        self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"], {"LEAD_SESSION": ""}); req = next(c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]); self.assertEqual(json.loads(req["extra"])["session"], "lead-loop")
    def test_14_concurrent_answer_survives_pass(self):
        self._put("a", "STATUS: green\n#10\n"); self.cfg["reviews"] = [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(self.task / "r.md")}]
        self.cfg["add_hook"] = [sys.executable, str(LOOP), "answer", "a", "--drop", "--dir", str(self.task)]; self._save()
        self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}]); self._run(LOOP, ["pass"]); it = self._items()[0]
        self.assertEqual(it.get("done"), "dropped"); self.assertNotIn("order", it)
        self.cfg["add_hook"] = [sys.executable, str(LOOP), "answer", "a", "Lead order", "--dir", str(self.task)]; self._save()
        self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}]); self._run(LOOP, ["pass"]); self.assertEqual(self._items()[0].get("order"), "Lead order")
        self.log.unlink(); self.cfg.update({"reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "accept"}], "add_hook": [sys.executable, str(LOOP), "answer", "a", "--drop", "--dir", str(self.task)]}); self._save()
        self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}]); self._run(LOOP, ["pass"])
        self.assertEqual(self._items()[0].get("done"), "dropped"); self.assertFalse(any(c["argv"][:2] == ["merge", "request"] for c in self._calls("ap")))
        self._set_items([{"key": "t", "kind": "text", "done": "text", "asked": "ready"}]); self._run(LOOP, ["answer", "t", "More"]); it = self._items()[0]; self.assertEqual(it.get("order"), "More"); self.assertNotIn("done", it)
    def test_15_worker_dying_twice_ends_in_ask(self):
        b = self.task / "b.md"; b.write_text("Work."); t0 = int(time.time())
        self._set_items([{"key": "w", "kind": "work", "brief": str(b), "model": "m", "author": "google", "n": 0}])
        for dt in (0, 240, 270, 510, 540): self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + dt)})
        it = self._items()[0]; self.assertEqual(it["n"], 2); self.assertIn("twice without a result", it.get("asked", ""))
        self.assertEqual(sum(c["argv"][:2] == ["tab", "create"] for c in self._calls("herdr")), 2)
        self._run(LOOP, ["answer", "w", "Retry"]); it = self._items()[0]; self.assertNotIn("restarted", it); self.assertNotIn("asked", it)
        for dt in (600, 840, 870, 1110): self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + dt)})
        self.assertEqual(self._items()[0]["n"], 4); self.assertIn("twice without a result", self._items()[0].get("asked", ""))
        self._put("w", "STATUS: green\n#10\n")
        for patch in ({"reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(b)}], "pr": {}},
                      {"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "CONFLICTING", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "SUCCESS"}]}}},
                      {"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "FAILURE"}]}}}):
            self.cfg.update(patch); self._save(); self._set_items([{"key": "w", "kind": "work", "pr": "10", "brief": str(b), "model": "m", "author": "google", "repo": "o/r", "restarted": t0}])
            self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 1200)}); self.assertNotIn("restarted", self._items()[0], patch); self.assertTrue(self._items()[0].get("order"), patch)
        self.cfg.update({"pr": {}, "reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(b)}]}); self._save()
        self._set_items([{"key": "w", "kind": "work", "pr": "10", "brief": str(b), "model": "m", "author": "google", "repo": "o/r", "rounds": 2, "since": OLD}])
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 1200)}); it = self._items()[0]; self.assertIn("third repair", it.get("asked", "")); self.assertEqual(it.get("since"), HEAD)
        self.log.unlink(); self.cfg["reviews"] = []; self._save()
        self._set_items([{"key": "w", "kind": "work", "pr": "10", "intent": "i1", "goal": str(b), "model": "m", "author": "google", "repo": "o/r", "clone": "/tmp/other"}])
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 1200)}); sd = self._calls("systemd-run")[0]["argv"]; self.assertIn("--clone", sd); self.assertEqual(sd[sd.index("--clone") + 1], "/tmp/other")
    def test_16_review_deleted_files_named_and_laid_beside(self):
        rdir, git, g = self._init_repo()
        (rdir / "keep.py").write_text("x = 1\n"); (rdir / "gone.py").write_text("SECRET_OLD_BODY_LINE = 42\n")
        g("add", "."); g("commit", "-m", "base"); g("update-ref", "refs/remotes/origin/main", "HEAD")
        g("checkout", "-b", "feat"); (rdir / "keep.py").write_text("x = 2\n"); (rdir / "gone.py").unlink()
        g("add", "-A"); g("commit", "-m", "delete gone"); head = g("rev-parse", "HEAD")
        goal = self.task / "g.md"; goal.write_text("Goal.")
        self.cfg.update({"real_git": git, "head": head, "adhoc_out": f"Verdict: accept\n{head}\n\nFine.\n"}); self._save()
        r = self._run(REVIEW, ["10", "--intent", "i1", "--goal-file", str(goal), "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(rdir), "--dir", str(self.task)])
        self.assertEqual(r.returncode, 0, r.stderr); ptxt = self._calls("prompt")[0]["text"]
        self.assertNotIn("SECRET_OLD_BODY_LINE", ptxt); self.assertIn("gone.py", ptxt)
        laid = self.task / "reviews/deleted" / f"pr10-{head[:8]}" / "gone.py"
        self.assertTrue(laid.is_file()); self.assertIn("SECRET_OLD_BODY_LINE", laid.read_text())
    def test_17_review_since_after_trunk_merge_uses_commits_and_cc(self):
        rdir, git, g = self._init_repo()
        (rdir / "a.py").write_text("a = 1\n"); (rdir / "m.py").write_text("m = 1\n"); (rdir / "s.py").write_text("s = 0\n")
        g("add", "."); g("commit", "-m", "base")
        g("checkout", "-b", "feat"); (rdir / "a.py").write_text("a = 2\nOLD_PR_CHUNK\n"); (rdir / "s.py").write_text("s = 1\n")
        g("add", "."); g("commit", "-m", "accepted commit"); acc = g("rev-parse", "HEAD")
        g("checkout", "main"); (rdir / "m.py").write_text("m = 2\nTRUNK_ONLY_CHUNK\n"); (rdir / "s.py").write_text("s = 2\n")
        g("add", "."); g("commit", "-m", "trunk move"); g("update-ref", "refs/remotes/origin/main", "HEAD")
        g("checkout", "feat"); subprocess.run([git, "-C", str(rdir), "merge", "--no-commit", "origin/main"], capture_output=True)
        (rdir / "s.py").write_text("s = MERGE_BOTH_SIDES_RESOLUTION\n"); g("add", "s.py"); g("commit", "-m", "merge main")
        (rdir / "b.py").write_text("AFTER_MERGE_CHUNK\n"); g("add", "."); g("commit", "-m", "after merge"); head = g("rev-parse", "HEAD")
        goal = self.task / "g.md"; goal.write_text("Goal.")
        self.cfg.update({"real_git": git, "head": head, "adhoc_out": f"Verdict: accept\n{head}\n\nFine.\n",
                         "reviews": [{"key": "ra", "head": acc, "verdict": "accept", "closed_at": "2026-12-22T10:00:00Z"}]}); self._save()
        r = self._run(REVIEW, ["10", "--intent", "i1", "--goal-file", str(goal), "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(rdir), "--dir", str(self.task), "--since", acc])
        self.assertEqual(r.returncode, 0, r.stderr); ptxt = self._calls("prompt")[0]["text"]
        self.assertIn("AFTER_MERGE_CHUNK", ptxt); self.assertIn("MERGE_BOTH_SIDES_RESOLUTION", ptxt); self.assertNotIn("OLD_PR_CHUNK", ptxt); self.assertNotIn("TRUNK_ONLY_CHUNK", ptxt)
    def test_18_review_refuses_more_than_8_parts(self):
        g = self.task / "g.md"; g.write_text("Goal."); sf = self.task / "status.json"
        self.cfg["diff"] = "".join(f"diff --git a/f{i}.py b/f{i}.py\n+{'x'*80}\n" for i in range(9)); self._save()
        r = self._run(REVIEW, self._rargs(g, "--part", "90", "--status-file", str(sf)))
        self.assertEqual(r.returncode, 2); self.assertEqual(json.loads(sf.read_text())["code"], "too_many_parts")
        self.assertFalse(any(c["argv"][:2] == ["review", "start"] for c in self._calls("ap")))
    def test_19_review_verdict_after_preface_and_rejects_misplaced(self):
        g = self.task / "g.md"; g.write_text("Goal.")
        self.cfg["adhoc_out"] = f"I inspected the diff and goal carefully.\n\n**Verdict: accept**\n`{HEAD}`\n\nLooks good.\n"; self._save()
        r = self._run(REVIEW, self._rargs(g)); self.assertEqual(r.returncode, 0, r.stderr); self.assertIn("Looks good.", r.stdout)
        for bad in (f"Note: Verdict: accept\n{HEAD}\n", f"Verdict: accept\n\n{HEAD}\n"):
            self.cfg["adhoc_out"] = bad; self._save()
            self.assertEqual(self._run(REVIEW, self._rargs(g)).returncode, 2, bad)
    def test_20_review_again_and_skip_data_file(self):
        g = self.task / "g.md"; g.write_text("Goal.")
        self.cfg["diff"] = "diff --git a/code.py b/code.py\n+real_change\ndiff --git a/data.json b/data.json\n+HUGE_DATA_PAYLOAD\ndiff --git a/data.json.bak b/data.json.bak\n+KEEP_BAK\n"; self._save()
        r = self._run(REVIEW, self._rargs(g, "--again", "act-rq-1: one more round", "--skip", "data.json"))
        self.assertEqual(r.returncode, 0, r.stderr)
        start = json.loads(next(c["extra"] for c in self._calls("ap") if c["argv"][:2] == ["review", "start"]))
        self.assertEqual(start["again"], "act-rq-1: one more round")
        ptxt = self._calls("prompt")[0]["text"]
        self.assertNotIn("HUGE_DATA_PAYLOAD", ptxt); self.assertIn("data.json", ptxt); self.assertIn("KEEP_BAK", ptxt)
    def test_21_earlier_loop_review_seen_and_not_restarted_or_abandoned(self):
        g = self.task / "g.md"; g.write_text("Goal."); self._put("r1", "STATUS: green\n#10\n")
        base = {"key": "r1", "kind": "work", "pr": "10", "intent": "i1", "goal": str(g), "model": "m", "author": "google", "repo": "o/r"}
        self.cfg.update({"pgrep": ["99999 python3 /root/workspace/work/x/scripts/review.py 10 --intent i1"], "reviews": [{"key": "rev1", "head": HEAD, "pull_request": 10, "status": "running", "session": "old-sess"}]}); self._save()
        self._set_items([base]); self._run(LOOP, ["pass"])
        self.assertEqual(len(self._calls("systemd-run")), 0); self.assertFalse(any(c["argv"][:2] == ["review", "close"] for c in self._calls("ap")))
        self.log.unlink(); self.cfg.update({"pgrep": ["99998 python3 /root/workspace/work/x/scripts/review.py 77 --intent i2"], "reviews": []}); self._save()
        self._set_items([base]); self._run(LOOP, ["pass"]); self.assertEqual(len(self._calls("systemd-run")), 0)
        self.log.unlink(); self.cfg["pgrep"] = []; self._save()
        with open(self.rlock, "a+") as lk:
            fcntl.flock(lk, fcntl.LOCK_EX | fcntl.LOCK_NB)
            self._set_items([base]); self._run(LOOP, ["pass"])
        self.assertEqual(len(self._calls("systemd-run")), 0)
    def test_22_stale_result_older_than_order_ignored_and_no_ci_wait_in_prompt(self):
        b = self.task / "b.md"; b.write_text("Work."); t0 = int(time.time())
        self._put("w", "STATUS: green\n#10\n", age=200)
        self._set_items([{"key": "w", "kind": "work", "pr": "10", "brief": str(b), "model": "m", "author": "google", "repo": "o/r", "pane": "p1", "told": t0 - 100}])
        self.cfg["agents"] = [{"pane_id": "p1", "agent_status": "working"}]; self._save()
        self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0)})
        self.assertEqual(len(self._calls("gh")), 0)
        self._set_items([{"key": "w", "kind": "work", "pr": "10", "brief": str(b), "model": "m", "author": "google", "repo": "o/r", "wt": "w1", "order": "Fix the bug", "order_at": t0}])
        self.cfg["agents"] = []; self._save(); self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 10)})
        lp = Path(self._items()[0]["launch_prompt"]).read_text()
        self.assertIn("Do NOT wait for the hosted checks", lp)
    def test_23_second_repair_removes_cause_and_third_goes_to_lead(self):
        b = self.task / "b.md"; b.write_text("Work."); rep = self.task / "rep.md"; rep.write_text("Verdict: repair\n" + HEAD + "\n\nx.py:1: bug\n")
        self._put("w", "STATUS: green\n#10\n")
        self.cfg["reviews"] = [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(rep)}]; self._save()
        self._set_items([{"key": "w", "kind": "work", "pr": "10", "brief": str(b), "model": "m", "author": "google", "repo": "o/r", "rounds": 1}])
        self._run(LOOP, ["pass"]); it = self._items()[0]
        self.assertEqual(it["rounds"], 2); self.assertIn("lcv-d32", it["order"]); self.assertIn("remove what makes the kind possible", it["order"])
        self._set_items([{"key": "w", "kind": "work", "pr": "10", "brief": str(b), "model": "m", "author": "google", "repo": "o/r", "rounds": 2}])
        self._run(LOOP, ["pass"]); it = self._items()[0]
        self.assertIn("third repair", it.get("asked", "")); self.assertNotIn("order", it)
    def test_24_overlap_writes_both_diffs_for_lead_and_never_approves(self):
        rdir, git, g = self._init_repo()
        (rdir / "guard.py").write_text("a = 1\nb = 1\nc = 1\nd = 1\ne = 1\n")
        g("add", "."); g("commit", "-m", "base")
        g("checkout", "-b", "feat"); (rdir / "guard.py").write_text("a = 1\nb = 1\nc = 1\nd = 1\ne = PR_CHANGE\n")
        g("add", "."); g("commit", "-m", "pr edit"); head = g("rev-parse", "HEAD")
        g("checkout", "main"); (rdir / "guard.py").write_text("a = MAIN_CHANGE\nb = 1\nc = 1\nd = 1\ne = 1\n")
        g("add", "."); g("commit", "-m", "main edit"); g("update-ref", "refs/remotes/origin/main", "HEAD")
        self._put("ov", "STATUS: green\n#10\n")
        self.cfg.update({"real_git": git, "head": head,
                         "reviews": [{"key": "r1", "head": head, "pull_request": 10, "status": "closed", "verdict": "accept"}],
                         "merges": [{"key": "m1", "head": head, "pull_request": 10, "status": "closed", "outcome": "needs_approval", "detail": ""}]}); self._save()
        self._set_items([{"key": "ov", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r", "clone": str(rdir)}])
        self._run(LOOP, ["pass"]); asked = self._items()[0].get("asked", "")
        self.assertIn("needs_approval", asked); self.assertIn("guard.py", asked)
        ov_file = self.task / "loop" / f"overlap-10-{head[:8]}.md"
        self.assertTrue(ov_file.is_file()); ov_txt = ov_file.read_text()
        self.assertIn("MAIN_CHANGE", ov_txt); self.assertIn("PR_CHANGE", ov_txt)
        self.assertFalse(any(c["argv"][:2] == ["merge", "approve"] for c in self._calls("ap")))
    def test_25_other_repo_ends_by_ap_merge_request_and_waits_on_check_not_passed(self):
        g = self.task / "other-goal.md"; g.write_text("Other repo goal."); self._put("oth", "STATUS: green\n#42\n")
        self._run(LOOP, ["add", "oth", "--dir", str(self.task), "--repo", "o/other", "--clone", "/tmp/other-clone", "--goal", str(g), "--intent", "i2", "--model", "m", "--author", "google", "--again", "act-rq-9: allow", "--skip", "big.json"])
        self._run(LOOP, ["pass"]); sd = self._calls("systemd-run")[0]["argv"]
        self.assertIn("o/other", sd); self.assertIn("/tmp/other-clone", sd); self.assertIn(str(g), sd); self.assertIn("--again", sd); self.assertIn("--skip", sd)
        self.log.unlink(); self.cfg.update({"reviews": [{"key": "r42", "head": HEAD, "pull_request": 42, "status": "closed", "verdict": "accept"}], "merge_req_rc": 10, "merge_req_out": '{"error":{"code":"check_not_passed"}}'}); self._save()
        self._run(LOOP, ["pass"]); self.assertFalse(self._items()[0].get("asked"))
        self.log.unlink(); self.cfg.update({"merge_req_rc": 0, "merge_req_out": '{"merge":"m42","status":"queued"}'}); self._save()
        self._run(LOOP, ["pass"]); req = next(c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"])
        self.assertEqual(json.loads(req["extra"])["repository"], "o/other"); self.assertEqual(json.loads(req["extra"])["pull_request"], 42)
    def test_26_import_takes_over_running_items_once(self):
        src = self.task / "agy/items.json"; (self.task / "reviews/goal-1014.md").write_text("G1014.")
        raw = [
            {"pr": "999", "key": "done-one", "wt": "done-one", "done": "MERGED", "model": "m", "author": "google"},
            {"pr": "1014", "key": "design-citations", "wt": "design-citations", "pane": None, "model": "m", "author": "google", "intent": "i1", "round": 3, "rounds": 1, "since": OLD, "told": 1700000000, "again": "act-rq-1: reason"},
            {"pr": "976", "key": "advance-pass", "wt": "ap-worker", "pane": None, "model": "m", "author": "google", "intent": "i1", "rounds": 3, "asked": "976: a third repair is asked for"},
            {"pr": "970", "key": "held-one", "wt": "held-one", "pane": None, "model": "m", "author": "google", "intent": "i1", "hold": "batch"},
            {"pr": "study-1", "key": "study-1", "text": True, "pane": "w1:p9", "model": "m", "author": "google", "quiet": True, "told": 1700000100},
        ]
        src.write_text(json.dumps(raw))
        r1 = self._run(LOOP, ["import", str(src), "--dir", str(self.task), "--repo", "o/r", "--clone", "/tmp/c"])
        self.assertEqual(r1.returncode, 0, r1.stderr); self.assertIn("imported 4", r1.stdout)
        by_k = {i["key"]: i for i in self._items()}
        self.assertEqual(set(by_k), {"design-citations", "advance-pass", "held-one", "study-1"})
        self.assertEqual(by_k["design-citations"]["again"], "act-rq-1: reason"); self.assertEqual(by_k["design-citations"]["goal"], str(self.task / "reviews/goal-1014.md"))
        self.assertEqual(by_k["design-citations"]["repo"], "o/r"); self.assertEqual(by_k["design-citations"]["clone"], "/tmp/c")
        self.assertEqual(by_k["study-1"]["kind"], "text"); self.assertNotIn("pr", by_k["study-1"]); self.assertEqual(by_k["study-1"]["pane"], "w1:p9")
        self.assertIn("held", by_k["held-one"].get("asked", ""))
        r2 = self._run(LOOP, ["import", str(src), "--dir", str(self.task), "--repo", "o/r", "--clone", "/tmp/c"])
        self.assertEqual(r2.returncode, 0); self.assertIn("imported 0", r2.stdout); self.assertEqual(json.loads(src.read_text()), raw)
if __name__ == "__main__": unittest.main()
