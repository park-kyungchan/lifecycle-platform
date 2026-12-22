"""Tests of lead-loop (PC workers via ap run) and lead-review using fake CLIs on PATH."""
import json, os, stat, subprocess, sys, tempfile, time, unittest
from pathlib import Path
REPO = Path(__file__).resolve().parent.parent
LOOP, REVIEW = REPO / "content/skills/lead/scripts/lead-loop", REPO / "content/skills/lead/scripts/lead-review"
HEAD, OLD, BASE = "a" * 40, "b" * 40, "c" * 40
FAKE_BODY = """#!/usr/bin/env python3
import json, os, subprocess, sys
cmd, a = os.path.basename(sys.argv[0]), sys.argv[1:]; S = json.loads(open(os.environ['FAKE_STATE']).read())
body = sys.stdin.read() if cmd in ('ap', 'ont') else None
open(os.environ['FAKE_LOG'], 'a').write(json.dumps({'cmd': cmd, 'argv': a, 'extra': body}) + '\\n')
if cmd == 'tailscale':
    sys.exit(S.get('ts_rc', 0))
elif cmd == 'gh':
    if S.get('add_hook'): h = S.pop('add_hook'); open(os.environ['FAKE_STATE'], 'w').write(json.dumps(S)); subprocess.run(h, check=True)
    if S.get('gh_rc'): sys.exit(S['gh_rc'])
    if a[:2] == ['pr', 'view']:
        pr = a[2]; print(json.dumps({'files': [{'path': p} for p in S['files'].get(pr, [])]} if 'files' in a else S['pr'].get(pr, {'state': 'OPEN', 'headRefOid': S['head'], 'mergeable': 'MERGEABLE', 'isDraft': False, 'statusCheckRollup': [{'name': 'rust', 'conclusion': 'SUCCESS'}], 'title': 'T', 'body': 'B', 'additions': 1, 'deletions': 0, 'changedFiles': 1, 'headRefName': 'b'})))
    elif a[:2] == ['pr', 'list']: print(json.dumps(S.get('pr_list', [])))
    elif a[:2] == ['pr', 'create']: print(S.get('pr_url', 'https://github.com/o/r/pull/42'))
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
    if 'fetch' in a: sys.exit(S['fetch_rc'])
    elif 'symbolic-ref' in a: print(S.get('git_branch', 'lc/w1'))
    elif 'status' in a: print(S.get('git_status', ''), end='')
    elif 'push' in a: sys.exit(S.get('push_rc', 0))
    elif 'merge-base' in a and '--is-ancestor' not in a: print(S['mb_since'] if a[-1] == S['old'] else S['base'])
    elif 'diff' in a: print(S['diff'], end=''); sys.exit(S['diff_rc'])
    elif 'show' in a: print('Review policy')
elif cmd == 'systemctl' and a[:1] == ['is-active']: ok = a[-1] in S['active']; print('active' if ok else 'inactive'); sys.exit(0 if ok else 3)
elif cmd == 'ap-adhoc-run':
    open(os.environ['FAKE_LOG'], 'a').write(json.dumps({'cmd': 'prompt', 'text': open(a[a.index('--prompt-file') + 1]).read()}) + '\\n')
    open(a[a.index('--out') + 1], 'w').write(S['adhoc_out']); sys.exit(S['adhoc_rc'])
"""
class LeadLoopTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.root = Path(self.tmp.name); self.bin, self.task = self.root / "bin", self.root / "task"
        self.bin.mkdir(); (self.task / "agy").mkdir(parents=True); (self.task / "reviews").mkdir(); (self.task / "wt/w1").mkdir(parents=True)
        self.log, self.state, self.policy = self.root / "calls.jsonl", self.root / "fake.json", self.root / "policy.json"
        self.policy.write_text(json.dumps({"quota_routing": {"min_remaining_percent": 2},
            "accounts": {"agy/implementer": ["/root/.agy-accounts/a"], "agy": ["/root/.agy-accounts/a"], "claude/opus": ["/root/.claude"], "codex": ["/root/.codex-template"]},
            "hosts": {"pc": {"stages": {"ssh": "apstage@ap-stages", "work": "/home/apstage/work/ap-stages"}}},
            "repositories": {"o/r": {"clone": str(self.task / "wt/w1")}}}))
        self.cfg = {"head": HEAD, "old": OLD, "base": BASE, "ts_rc": 0, "quota": {"agy": 50, "claude": 50}, "pr": {}, "files": {},
                    "reviews": [], "merges": [], "active": [], "diff": "diff --git a/x.py b/x.py\n+ok\n", "diff_rc": 0, "fetch_rc": 0,
                    "mb_since": BASE, "adhoc_out": f"Verdict: accept\n{HEAD}\n\nFine.\n", "adhoc_rc": 0, "merge_req_rc": 0,
                    "merge_req_out": '{"merge":"m1","status":"queued"}', "add_hook": None, "git_branch": "lc/w1", "git_status": "", "push_rc": 0}
        self._save(); disp = self.bin / "_fake.py"; disp.write_text(FAKE_BODY); disp.chmod(disp.stat().st_mode | stat.S_IEXEC)
        for name in ("tailscale", "gh", "ap", "ont", "git", "systemd-run", "systemctl", "ap-adhoc-run"): (self.bin / name).symlink_to(disp)
    def tearDown(self): self.tmp.cleanup()
    def _save(self): self.state.write_text(json.dumps(self.cfg))
    def _calls(self, cmd=None): return [r for r in ([json.loads(x) for x in self.log.read_text().splitlines() if x.strip()] if self.log.exists() else []) if cmd is None or r["cmd"] == cmd]
    def _run(self, script, args, extra=None):
        env = {**os.environ, "PATH": f"{self.bin}:{os.environ['PATH']}", "FAKE_STATE": str(self.state), "FAKE_LOG": str(self.log), "AP_POLICY": str(self.policy), "LEAD_SESSION": "sess-1", "ONT_ROLE": "lead", **(extra or {})}
        return subprocess.run([sys.executable, str(script), *args], cwd=self.task, env=env, text=True, capture_output=True, timeout=30)
    def _put(self, key, text): (self.task / "agy" / f"{key}.result.md").write_text(text)
    def _items(self): return json.loads((self.task / "loop/items.json").read_text())
    def _set_items(self, rows): (self.task / "loop").mkdir(exist_ok=True); (self.task / "loop/items.json").write_text(json.dumps(rows))
    def _rargs(self, g, *extra): return ["10", "--intent", "i1", "--goal-file", str(g), "--author", "google", "--runtime", "claude", "--model", "opus", "--repo", "o/r", "--clone", str(self.task), "--dir", str(self.task), *extra]
    def _finish_run(self, out_path, rec, text="STATUS: green\nDone.\n"):
        Path(out_path).write_text(text); Path(f"{out_path}.run.json").write_text(json.dumps(rec))
    def test_01_pc_worker_launch_and_idempotence(self):
        b = self.task / "b.md"; b.write_text("Add one sentence to README.")
        self._set_items([{"key": "w1", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": "lc/w1", "repo": "o/r", "n": 0}])
        self.assertEqual(self._run(LOOP, ["pass"]).returncode, 0)
        sd = self._calls("systemd-run"); self.assertEqual(len(sd), 1); it = self._items()[0]
        req = json.loads((self.task / "loop" / "w1-1.req.json").read_text())
        self.assertEqual((req["host"], req["role"], req["runtime"], req["model"], req["effort"]), ("pc", "implementer", "agy", "gemini-4-neon-high", "high"))
        self.assertEqual(req["cwd"], str((self.task / "wt/w1").resolve())); self.assertIn("scratch", req["limits"])
        self.assertNotIn(Path(req["out"]).name, Path(req["prompt"]).read_text()); self.assertIn("Add one sentence", Path(req["prompt"]).read_text())
        self.log.unlink(); self.cfg["active"] = [it["worker_unit"]]; self._save(); self._run(LOOP, ["pass"])
        self.assertEqual(len(self._calls("systemd-run")), 0)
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
        self._put("a", "STATUS: red\nfail\n"); self._put("b", "STATUS: green\n#11\n")
        self.cfg["reviews"] = [{"key": "revb", "head": HEAD, "pull_request": 11, "status": "closed", "verdict": "accept"}]; self._save()
        self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}, {"key": "b", "kind": "work", "pr": "11", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"]); by_k = {i["key"]: i for i in self._items()}; reqs = [c for c in self._calls("ap") if c["argv"][:2] == ["merge", "request"]]
        self.assertTrue(by_k["a"].get("asked")); self.assertEqual(len(reqs), 1); self.assertIn('"pull_request": 11', reqs[0]["extra"])
    def test_06_pc_off_waits_without_vps_fallback_and_pr_lands(self):
        b = self.task / "b.md"; b.write_text("Work."); self._put("b", "STATUS: green\n#11\n")
        self.cfg.update({"ts_rc": 1, "reviews": [{"key": "revb", "head": HEAD, "pull_request": 11, "status": "closed", "verdict": "accept"}]}); self._save()
        self._set_items([{"key": "a", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": "lc/w1", "repo": "o/r"},
                         {"key": "b", "kind": "work", "pr": "11", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"]); by_k = {i["key"]: i for i in self._items()}
        self.assertEqual(len(self._calls("systemd-run")), 0); self.assertFalse(by_k["a"].get("asked")); self.assertTrue(any(c["argv"][:2] == ["merge", "request"] for c in self._calls("ap")))
        # Even after launch, pc_unreachable/pc_busy restores order and waits; pc_signed_out asks.
        out = self.task / "loop/a-1.out.md"; self._finish_run(out, {"state": "failed", "host": "pc", "host_reason": "pc_unreachable", "runtime": "agy", "model": "gemini-4-neon-high"}, "")
        self.cfg["ts_rc"] = 0; self._save(); self._set_items([{"key": "a", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": "lc/w1", "repo": "o/r", "n": 1, "worker_unit": "lead-worker-a-1", "worker_out": str(out), "worker_order": "Fix it."}])
        self._run(LOOP, ["pass"]); it = self._items()[0]; self.assertFalse(it.get("asked")); self.assertEqual(it.get("order"), "Fix it."); self.assertNotIn("worker_unit", it)
        self._finish_run(out, {"state": "failed", "host": "pc", "host_reason": "pc_signed_out", "runtime": "claude", "model": "opus"}, "")
        self._set_items([{"key": "a", "kind": "work", "brief": str(b), "model": "opus", "author": "anthropic", "wt": "w1", "branch": "lc/w1", "repo": "o/r", "n": 1, "worker_unit": "lead-worker-a-1", "worker_out": str(out)}])
        self._run(LOOP, ["pass"]); self.assertIn("pc_signed_out", self._items()[0].get("asked", ""))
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
        self.cfg["add_hook"] = [sys.executable, str(LOOP), "add", "mid", "--dir", str(self.task), "--kind", "text", "--brief", str(b), "--model", "gemini-4-neon-high", "--author", "google"]
        self._save(); self._set_items([{"key": "a", "kind": "work", "pr": "10", "model": "m", "author": "google", "repo": "o/r"}])
        self._run(LOOP, ["pass"]); self.assertEqual({i["key"] for i in self._items()}, {"a", "mid"})
    def test_10_patch_applied_pushed_to_order_branch_and_refuses_main(self):
        b = self.task / "b.md"; b.write_text("Work."); (self.task / "loop").mkdir(exist_ok=True); out = self.task / "loop/w1-1.out.md"
        self._finish_run(out, {"state": "ok", "host": "pc", "patch": {"bytes": 42, "files": 1}}, "STATUS: green\nFindings: none.\nQuestions: none.\n")
        self.cfg["git_status"] = " M README.md\n"; self._save()
        self._set_items([{"key": "w1", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": "lc/w1", "repo": "o/r", "n": 1, "worker_unit": "lead-worker-w1-1", "worker_out": str(out)}])
        self._run(LOOP, ["pass"]); it = self._items()[0]
        self.assertEqual(it.get("pr"), "42"); self.assertIn("Findings: none.", (self.task / "agy/w1.result.md").read_text())
        pushes = [c["argv"] for c in self._calls("git") if "push" in c["argv"]]
        self.assertEqual(len(pushes), 1); self.assertIn("HEAD:refs/heads/lc/w1", pushes[0]); self.assertNotIn("--force", pushes[0])
        self.assertTrue(any(c["argv"][:2] == ["pr", "create"] and "--draft" in c["argv"] for c in self._calls("gh")))
        # --no-push leaves patch in worktree without pushing or opening a PR.
        self.log.unlink(); self._set_items([{"key": "w1", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": "lc/w1", "repo": "o/r", "no_push": True, "n": 1, "worker_unit": "lead-worker-w1-1", "worker_out": str(out)}])
        self._run(LOOP, ["pass"]); self.assertEqual(self._items()[0].get("done"), "patched"); self.assertFalse(any("push" in c["argv"] for c in self._calls("git")))
        # Unsafe branches are refused before git runs.
        for bad in ("main", "../main", "HEAD", "lc/a..b"):
            self.log.unlink(missing_ok=True)
            self._set_items([{"key": "w1", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": bad, "repo": "o/r", "n": 1, "worker_unit": "lead-worker-w1-1", "worker_out": str(out)}])
            self._run(LOOP, ["pass"]); self.assertIn("branch", self._items()[0].get("asked", "")); self.assertEqual(len(self._calls("git")), 0)
    def test_11_floor_binds_pc_workers_not_reviews_and_slot_cap(self):
        b = self.task / "b.md"; b.write_text("Study."); self._put("rev", "STATUS: green\n#10\n"); self._put("doc", "STATUS: green\n#11\n")
        self.cfg.update({"quota": {"agy": 5, "claude": 5}, "files": {"10": ["crates/ap/src/x.rs"], "11": ["docs/a.md"]}}); self._save()
        self._set_items([{"key": "rev", "kind": "work", "pr": "10", "intent": "i1", "goal": str(b), "model": "m", "author": "google", "repo": "o/r"},
                         {"key": "doc", "kind": "work", "pr": "11", "intent": "i1", "goal": str(b), "model": "m", "author": "google", "repo": "o/r"},
                         {"key": "study", "kind": "text", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "clone": str(self.task / "wt/w1")}])
        self._run(LOOP, ["pass", "--floor", "15"]); sd = self._calls("systemd-run")
        self.assertEqual(len(sd), 2); self.assertIn("opus", sd[0]["argv"]); self.assertIn("sonnet", sd[1]["argv"])
        # Four active PC workers cap launching a fifth.
        self.log.unlink(); self.cfg.update({"quota": {"agy": 50, "claude": 50}, "active": [f"lead-worker-x{i}-1" for i in range(4)]}); self._save()
        self._set_items([{"key": f"x{i}", "kind": "work", "worker_unit": f"lead-worker-x{i}-1", "worker_out": str(self.task / f"loop/x{i}.out.md"), "told": time.time()} for i in range(4)] +
                        [{"key": "study", "kind": "text", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "clone": str(self.task / "wt/w1")}])
        self._run(LOOP, ["pass", "--floor", "15"]); self.assertEqual(len(self._calls("systemd-run")), 0)
    def test_12_repair_runs_fixer_on_pc_and_silent_stops_ask(self):
        b = self.task / "b.md"; b.write_text("Work."); rep = self.task / "rep.md"; rep.write_text("Fix foo.py:1.")
        t0 = int(time.time()); base = {"key": "k", "kind": "work", "brief": str(b), "model": "gemini-4-neon-high", "author": "google", "wt": "w1", "branch": "lc/w1", "pr": "10", "repo": "o/r"}
        self._put("k", "STATUS: green\n#10\n"); self.cfg["reviews"] = [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(rep)}]; self._save()
        self._set_items([base]); self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0)})
        self.assertIn("repair", self._items()[0].get("order", ""))
        self.log.unlink(); self._run(LOOP, ["pass"], {"LEAD_NOW": str(t0 + 10)})
        req = json.loads((self.task / "loop/k-1.req.json").read_text()); self.assertEqual((req["host"], req["role"]), ("pc", "fixer"))
        self.assertIn("Fix foo.py:1.", Path(req["prompt"]).read_text())
        for patch, item in [({"reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(rep)}]}, {**base, "repaired_head": HEAD}),
                            ({"reviews": [{"key": "r1", "head": HEAD, "pull_request": 10, "status": "closed", "verdict": "repair", "report": str(rep)}]}, {**base, "rounds": 2, "since": OLD}),
                            ({"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "FAILURE"}]}}}, {**base, "red_told": HEAD}),
                            ({"reviews": [], "pr": {"10": {"state": "OPEN", "headRefOid": HEAD, "mergeable": "MERGEABLE", "isDraft": False, "statusCheckRollup": [{"name": "rust", "conclusion": "CANCELLED"}]}}}, base)]:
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
if __name__ == "__main__": unittest.main()
