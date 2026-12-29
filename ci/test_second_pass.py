"""Tests of content/skills/lead/scripts/second-pass using fake gh and ap CLIs."""
import json
import os
import shlex
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "content/skills/lead/scripts/second-pass"
REAL_TEMPLATE = REPO / "content/skills/lead/assets/second-pass.md"

FAKE_CLI = r"""#!/usr/bin/env python3
import json, os, sys
cmd = os.path.basename(sys.argv[0])
argv = sys.argv[1:]
state = json.loads(open(os.environ["FAKE_STATE"], encoding="utf-8").read())
body = sys.stdin.read() if cmd in ("ap", "ont") else None
with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as fh:
    fh.write(json.dumps({"cmd": cmd, "argv": argv, "stdin": body}) + "\n")

if cmd == "gh":
    if state.get("gh_rc"):
        sys.stderr.write(state.get("gh_err", "gh failed\n"))
        sys.exit(state["gh_rc"])
    print(json.dumps({"headRefOid": state["pr_head"]}))
elif cmd == "ap":
    req = json.loads(body)
    scratch = req["limits"]["scratch"]
    scratch_exists = os.path.exists(scratch)
    parent_is_dir = os.path.isdir(os.path.dirname(scratch))
    with open(os.environ["FAKE_LOG"], "a", encoding="utf-8") as fh:
        fh.write(json.dumps({
            "cmd": "ap_check",
            "scratch_exists": scratch_exists,
            "parent_is_dir": parent_is_dir,
            "prompt_text": open(req["prompt"], encoding="utf-8").read(),
        }) + "\n")
    if state.get("ap_stderr"):
        sys.stderr.write(state["ap_stderr"])
    if state.get("ap_rc") == 2:
        sys.exit(2)
    out_text = state.get("ap_answer", "none for 1, 2, 3, 4, 5, 6: ok\nfaults: 0\nnone against.\n")
    rec = state.get("ap_record", {"state": "ok", "cause": None, "unmet": None})
    if rec.get("state") == "ok":
        with open(req["out"], "w", encoding="utf-8") as fh:
            fh.write(out_text)
    print(json.dumps(rec))
    sys.exit(state.get("ap_rc", 0))
elif cmd == "ont":
    sys.stderr.write("ont must not be called\n")
    sys.exit(99)
"""

TEMPLATE = "BASE={{base}}\nHEAD={{head}}\nGOAL:\n{{goal}}\nEND\n"


def _git(repo, *args):
    return subprocess.run(
        ["git", "-C", str(repo), "-c", "user.name=t", "-c", "user.email=t@example.invalid", *args],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()


def _snapshot(root):
    snap = {}
    for p in sorted(root.rglob("*")):
        rel = str(p.relative_to(root))
        st = p.lstat()
        snap[rel] = (st.st_mode, st.st_size, p.read_bytes() if stat.S_ISREG(st.st_mode) else None)
    return snap


class SecondPassTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.bin = self.root / "bin"
        self.bin.mkdir()
        self.log = self.root / "log.jsonl"
        self.state_file = self.root / "state.json"
        self.policy_file = self.root / "policy.json"
        self.policy_file.write_text(json.dumps({"front_end": {"writers": ["opus"], "paths": ["**/*.css", "**/res/layout*/**"]}}), encoding="utf-8")
        for name in ("gh", "ap", "ont"):
            p = self.bin / name
            p.write_text(FAKE_CLI, encoding="utf-8")
            p.chmod(0o755)
        self.skill = self.root / "skill"
        (self.skill / "scripts").mkdir(parents=True)
        (self.skill / "assets").mkdir(parents=True)
        self.script = self.skill / "scripts/second-pass"
        self.template = self.skill / "assets/second-pass.md"
        if SCRIPT.exists():
            shutil.copy2(SCRIPT, self.script)
            self.script.chmod(0o755)
        self.template.write_text(TEMPLATE, encoding="utf-8")

        self.wt = self.root / "wt"
        self.wt.mkdir()
        _git(self.wt, "init", "-q", "-b", "main")
        (self.wt / "a.txt").write_text("base\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "base")
        self.base = _git(self.wt, "rev-parse", "HEAD")
        _git(self.wt, "update-ref", "refs/remotes/origin/main", self.base)
        _git(self.wt, "remote", "add", "origin", "https://github.com/owner/repo.git")
        _git(self.wt, "checkout", "-qb", "feat")
        (self.wt / "a.txt").write_text("changed\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "feat")
        self.head = _git(self.wt, "rev-parse", "HEAD")

        self.goal = self.root / "goal.txt"
        self.goal.write_text("Fix the bug.\n", encoding="utf-8")
        self.out = self.root / "out" / "answer.md"

    def tearDown(self):
        self.tmp.cleanup()

    def _run(self, extra_args, state, env_extra=None, use_repo_script=False):
        self.state_file.write_text(json.dumps(state), encoding="utf-8")
        if self.log.exists():
            self.log.unlink()
        env = os.environ.copy()
        env["PATH"] = f"{self.bin}:{env['PATH']}"
        env["FAKE_STATE"] = str(self.state_file)
        env["FAKE_LOG"] = str(self.log)
        env["AP_POLICY_FILE"] = str(self.policy_file)
        if env_extra:
            env.update(env_extra)
        target = SCRIPT if use_repo_script else self.script
        cmd = [sys.executable, str(target), *extra_args]
        return subprocess.run(cmd, env=env, capture_output=True, text=True)

    def _events(self):
        if not self.log.exists():
            return []
        return [json.loads(ln) for ln in self.log.read_text(encoding="utf-8").splitlines()]

    def test_script_exists_and_executable(self):
        self.assertTrue(SCRIPT.is_file(), f"missing {SCRIPT}")
        self.assertTrue(os.access(SCRIPT, os.X_OK), f"{SCRIPT} is not executable")

    def test_request_members_default_high_and_output(self):
        before = _snapshot(self.wt)
        record = {
            "state": "ok",
            "cause": None,
            "unmet": None,
            "start": "2026-12-27T08:00:00Z",
            "end": "2026-12-27T08:01:23Z",
            "turns": 3,
            "tokens": {"input": 1000, "output": 250, "cache_read": 400, "cache_creation": 0},
        }
        ans = "FAULT 1 (question 1): a.txt:1; x; y; z\nnone for 2, 3, 4, 5, 6: ok\nfaults: 1\nnone against.\n"
        p = self._run(
            ["42", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head, "ap_answer": ans, "ap_record": record},
        )
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(p.stdout, ans)
        self.assertIn("83s", p.stderr)
        self.assertIn("input=1000", p.stderr)
        self.assertIn("output=250", p.stderr)
        self.assertIn("cache_read=400", p.stderr)
        self.assertIn("cache_creation=0", p.stderr)
        self.assertIn("turns=3", p.stderr)
        self.assertEqual(_snapshot(self.wt), before)

        events = self._events()
        self.assertFalse(any(e["cmd"] == "ont" for e in events))
        gh_ev = [e for e in events if e["cmd"] == "gh"]
        self.assertEqual(len(gh_ev), 1)
        self.assertEqual(gh_ev[0]["argv"][:3], ["pr", "view", "42"])
        self.assertIn("-R", gh_ev[0]["argv"])
        self.assertEqual(gh_ev[0]["argv"][gh_ev[0]["argv"].index("-R") + 1], "owner/repo")

        ap_ev = [e for e in events if e["cmd"] == "ap"]
        self.assertEqual(len(ap_ev), 1)
        self.assertEqual(ap_ev[0]["argv"], ["run"])
        req = json.loads(ap_ev[0]["stdin"])
        self.assertEqual(set(req.keys()), {
            "role", "runtime", "model", "effort", "host", "account",
            "cwd", "prompt", "out", "timeout_seconds", "place_wait_seconds", "limits",
        })
        self.assertEqual(req["role"], "reviewer")
        self.assertEqual(req["runtime"], "agy")
        self.assertEqual(req["model"], "gemini-helium-high")
        self.assertEqual(req["effort"], "high")
        self.assertEqual(req["host"], "pc")
        self.assertEqual(req["account"], "/root/.agy-accounts/a")
        self.assertEqual(req["cwd"], str(self.wt.resolve()))
        self.assertEqual(req["prompt"], f"{self.out.resolve()}.prompt.md")
        self.assertEqual(req["out"], str(self.out.resolve()))
        self.assertEqual(req["timeout_seconds"], 1500)
        self.assertEqual(req["place_wait_seconds"], 3600)
        self.assertEqual(list(req["limits"].keys()), ["scratch"])
        chk = [e for e in events if e["cmd"] == "ap_check"][0]
        self.assertFalse(chk["scratch_exists"])
        self.assertTrue(chk["parent_is_dir"])
        self.assertFalse(os.path.exists(os.path.dirname(req["limits"]["scratch"])))
        expected_prompt = f"BASE={self.base}\nHEAD={self.head}\nGOAL:\nFix the bug.\n\nEND\n"
        self.assertEqual(Path(req["prompt"]).read_text(encoding="utf-8"), expected_prompt)
        self.assertEqual(chk["prompt_text"], expected_prompt)

    def test_effort_medium(self):
        p = self._run(
            ["7", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out), "--effort", "medium"],
            {"pr_head": self.head},
        )
        self.assertEqual(p.returncode, 0, p.stderr)
        req = json.loads([e for e in self._events() if e["cmd"] == "ap"][0]["stdin"])
        self.assertEqual(req["model"], "gemini-helium-medium")
        self.assertEqual(req["effort"], "medium")
        gh_ev = [e for e in self._events() if e["cmd"] == "gh"][0]
        self.assertEqual(gh_ev["argv"][gh_ev["argv"].index("-R") + 1], "owner/repo")

    def test_goal_special_chars_literal(self):
        tricky = "Run $(x), `echo hi`, a&b, c\\d, \\1, \\g<0>, and keep {{head}} {{base}} literal.\n"
        self.goal.write_text(tricky, encoding="utf-8")
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head},
        )
        self.assertEqual(p.returncode, 0, p.stderr)
        prompt = Path(f"{self.out}.prompt.md").read_text(encoding="utf-8")
        self.assertEqual(prompt, f"BASE={self.base}\nHEAD={self.head}\nGOAL:\n{tricky}\nEND\n")

    def test_dirty_worktree_refused(self):
        (self.wt / "a.txt").write_text("dirty\n", encoding="utf-8")
        before = _snapshot(self.wt)
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head},
        )
        self.assertEqual(p.returncode, 1)
        self.assertEqual(len(p.stderr.strip().splitlines()), 1)
        self.assertIn("git", p.stderr)
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))
        self.assertEqual(_snapshot(self.wt), before)

    def test_other_head_refused(self):
        other = "b" * 40
        before = _snapshot(self.wt)
        p = self._run(
            ["9", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": other},
        )
        self.assertEqual(p.returncode, 1)
        self.assertEqual(len(p.stderr.strip().splitlines()), 1)
        self.assertIn("git", p.stderr)
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))
        self.assertEqual(_snapshot(self.wt), before)

    def test_state_not_ok_refused(self):
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head, "ap_rc": 3, "ap_record": {"state": "failed", "cause": {"code": "error_result", "at": "model"}, "unmet": None}},
        )
        self.assertEqual(p.returncode, 1)
        self.assertEqual(p.stdout, "")
        self.assertIn("failed", p.stderr)
        self.assertIn("error_result", p.stderr)

    def test_ap_refusal_exit_2_refused(self):
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head, "ap_rc": 2, "ap_stderr": json.dumps({"error": {"code": "limits_unavailable", "field": "limits", "detail": "no bwrap"}}) + "\n"},
        )
        self.assertEqual(p.returncode, 1)
        self.assertIn("limits_unavailable", p.stderr)

    def test_front_end_refused_from_policy_fallback(self):
        (self.wt / "styles").mkdir()
        (self.wt / "styles/app.css").write_text("body{}\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "css")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        before = _snapshot(self.wt)
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head2},
        )
        self.assertEqual(p.returncode, 1)
        self.assertIn("styles/app.css", p.stderr)
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))
        self.assertEqual(_snapshot(self.wt), before)

    def test_front_end_refused_from_repo_list_and_not_intersection(self):
        # origin/main holds ci/front-end.json with ui/**/*.tsx and no `not`.
        _git(self.wt, "checkout", "-q", "main")
        (self.wt / "ci").mkdir()
        (self.wt / "ci/front-end.json").write_text(json.dumps({"paths": ["ui/**/*.tsx"]}), encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "fe-list")
        base2 = _git(self.wt, "rev-parse", "HEAD")
        _git(self.wt, "update-ref", "refs/remotes/origin/main", base2)
        _git(self.wt, "checkout", "-qb", "feat2")
        # Branch tries to add `not` in ci/front-end.json AND edits ui/a.tsx -> both refused.
        (self.wt / "ci/front-end.json").write_text(json.dumps({"paths": ["ui/**/*.tsx"], "not": ["ui/a.tsx"]}), encoding="utf-8")
        (self.wt / "ui").mkdir()
        (self.wt / "ui/a.tsx").write_text("x\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "ui")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head2},
        )
        self.assertEqual(p.returncode, 1)
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

        # When both commits share `not`, excluded path passes.
        _git(self.wt, "checkout", "-q", "main")
        (self.wt / "ci/front-end.json").write_text(json.dumps({"paths": ["ui/**/*.tsx"], "not": ["ui/ok.tsx"]}), encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "fe-not")
        base3 = _git(self.wt, "rev-parse", "HEAD")
        _git(self.wt, "update-ref", "refs/remotes/origin/main", base3)
        _git(self.wt, "checkout", "-qb", "feat3")
        (self.wt / "ui").mkdir(exist_ok=True)
        (self.wt / "ui/ok.tsx").write_text("ok\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "ui-ok")
        head3 = _git(self.wt, "rev-parse", "HEAD")
        p2 = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head3},
        )
        self.assertEqual(p2.returncode, 0, p2.stderr)

    def test_missing_template_refused(self):
        self.template.unlink()
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head},
        )
        self.assertEqual(p.returncode, 1)
        self.assertIn("second-pass.md", p.stderr)
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

    def test_real_template_placeholders_once(self):
        text = REAL_TEMPLATE.read_text(encoding="utf-8")
        for placeholder in ("{{base}}", "{{head}}", "{{goal}}"):
            self.assertEqual(text.count(placeholder), 1, placeholder)

    def test_private_changed_path_refused(self):
        (self.wt / "private").mkdir()
        (self.wt / "private/note.txt").write_text("x\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "private-exact")
        head_exact = _git(self.wt, "rev-parse", "HEAD")
        p_exact = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head_exact},
        )
        self.assertEqual(p_exact.returncode, 1)
        self.assertIn("private/note.txt", p_exact.stderr)
        self.assertFalse(Path(f"{self.out}.prompt.md").exists())
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

        for i in range(1, 7):
            d = self.wt / f"private-{i}"
            d.mkdir()
            (d / "note.txt").write_text("x\n", encoding="utf-8")
        _git(self.wt, "add", ".")
        _git(self.wt, "commit", "-qm", "private-dirs")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head2},
        )
        self.assertEqual(p.returncode, 1)
        listed = p.stderr.strip().split(": ", 2)[-1].split(", ")
        self.assertEqual(len(listed), 5)
        self.assertFalse(Path(f"{self.out}.prompt.md").exists())
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

    def test_ignored_sensitive_path_refused(self):
        (self.wt / ".gitignore").write_text("ignored-*/\n*.csv\n", encoding="utf-8")
        _git(self.wt, "add", ".gitignore")
        _git(self.wt, "commit", "-qm", "gitignore")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        (self.wt / "ignored-a").mkdir()
        (self.wt / "ignored-a/pupil-list.txt").write_text("x\n", encoding="utf-8")
        (self.wt / "ignored-students").mkdir()
        (self.wt / "ignored-students/x.txt").write_text("x\n", encoding="utf-8")
        (self.wt / "ignored-private").mkdir()
        (self.wt / "ignored-private/x.txt").write_text("x\n", encoding="utf-8")
        (self.wt / "foo_student.csv").write_text("x\n", encoding="utf-8")
        (self.wt / "bar.pupils.csv").write_text("x\n", encoding="utf-8")
        (self.wt / "z_private.csv").write_text("x\n", encoding="utf-8")
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head2},
        )
        self.assertEqual(p.returncode, 1)
        self.assertIn("ignored path", p.stderr)
        self.assertEqual(len(p.stderr.strip().splitlines()), 1)
        # At most five paths listed.
        listed = p.stderr.strip().split(": ", 2)[-1].split(", ")
        self.assertLessEqual(len(listed), 5)
        self.assertFalse(Path(f"{self.out}.prompt.md").exists())
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

    def test_ignored_nested_dir_sensitive_path_refused(self):
        (self.wt / ".gitignore").write_text("data/\nbuild/\n", encoding="utf-8")
        _git(self.wt, "add", ".gitignore")
        _git(self.wt, "commit", "-qm", "gitignore-dirs")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        for rel in ("data/students.csv", "build/private/roster.csv"):
            full = self.wt / rel
            full.parent.mkdir(parents=True, exist_ok=True)
            full.write_text("x\n", encoding="utf-8")
            p = self._run(
                ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
                {"pr_head": head2},
            )
            full.unlink()
            self.assertEqual(p.returncode, 1, rel)
            self.assertIn(rel, p.stderr)
            self.assertFalse(Path(f"{self.out}.prompt.md").exists())
            self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

    def test_ignored_target_and_node_modules_pass(self):
        (self.wt / ".gitignore").write_text("target/\nnode_modules/\n", encoding="utf-8")
        _git(self.wt, "add", ".gitignore")
        _git(self.wt, "commit", "-qm", "gitignore-deps")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        (self.wt / "target/debug").mkdir(parents=True)
        (self.wt / "target/debug/app").write_text("bin\n", encoding="utf-8")
        (self.wt / "target/private").mkdir(parents=True)
        (self.wt / "target/private/x").write_text("bin\n", encoding="utf-8")
        (self.wt / "node_modules/pkg").mkdir(parents=True)
        (self.wt / "node_modules/pkg/index.js").write_text("ok\n", encoding="utf-8")
        (self.wt / "node_modules/x").mkdir(parents=True)
        (self.wt / "node_modules/x/private.js").write_text("ok\n", encoding="utf-8")
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head2},
        )
        self.assertEqual(p.returncode, 0, p.stderr)

    def test_newline_in_path_refused(self):
        (self.wt / ".gitignore").write_text("*.csv\n", encoding="utf-8")
        _git(self.wt, "add", ".gitignore")
        _git(self.wt, "commit", "-qm", "gitignore-nl")
        head2 = _git(self.wt, "rev-parse", "HEAD")
        (self.wt / "line1\nline2_students.csv").write_text("x\n", encoding="utf-8")
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": head2},
        )
        self.assertEqual(p.returncode, 1)
        self.assertEqual(len(p.stderr.strip().splitlines()), 1)
        self.assertIn("line1\\nline2_students.csv", p.stderr)
        self.assertFalse(Path(f"{self.out}.prompt.md").exists())
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

    def test_answer_empty_refused(self):
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head, "ap_answer": ""},
        )
        self.assertEqual(p.returncode, 1)
        self.assertEqual(p.stdout, "")
        self.assertIn("not looked at:", p.stderr)

    def test_answer_cut_before_faults_line_refused(self):
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head, "ap_answer": "none for 1: looked at main\n"},
        )
        self.assertEqual(p.returncode, 1)
        self.assertEqual(p.stdout, "")
        self.assertIn("not looked at:", p.stderr)

    def test_answer_whole_accepted(self):
        body = "none for 1, 2, 3, 4, 5, 6: looked at main\nfaults: 0\nnone against.\n"
        p = self._run(
            ["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(self.wt), "--out", str(self.out)],
            {"pr_head": self.head, "ap_answer": body},
        )
        self.assertEqual(p.returncode, 0, p.stderr)
        self.assertEqual(p.stdout, body)

    def _run_pr(self, head=None, wt=None, env_extra=None, **state):
        return self._run(["1", "--repo", "owner/repo", "--goal-file", str(self.goal), "--worktree", str(wt or self.wt), "--out", str(self.out)], {"pr_head": head or self.head, **state}, env_extra=env_extra)

    def test_missing_unreadable_or_invalid_fe_policy_refused(self):
        pf = self.root / "bad-policy.json"
        for body in (None, "{bad", "[]", "{}", '{"front_end":{"paths":[]}}', '{"front_end":{"paths":[1]}}'):
            if body is not None: pf.write_text(body, encoding="utf-8")
            p = self._run_pr(env_extra={"AP_POLICY_FILE": str(self.root / "missing.json" if body is None else pf)})
            self.assertEqual((p.returncode, len(p.stderr.strip().splitlines()), any(e["cmd"] == "ap" for e in self._events())), (1, 1, False), repr(body))

    def test_changed_sensitive_data_vs_code(self):
        def add(rels, msg):
            for r in rels:
                (self.wt / r).parent.mkdir(parents=True, exist_ok=True); (self.wt / r).write_text(f"{msg}\n", encoding="utf-8")
            _git(self.wt, "add", "."); _git(self.wt, "commit", "-qm", msg)
            return _git(self.wt, "rev-parse", "HEAD")
        _git(self.wt, "checkout", "-qb", "code-ok", "origin/main")
        self.assertEqual(self._run_pr(add(("src/student-view.ts", "private_notes.py"), "c")).returncode, 0)
        self.out.unlink(); Path(f"{self.out}.prompt.md").unlink()
        for bad in ("docs/student_list.CSV", "src/private.json", "tests/private.json"):
            _git(self.wt, "checkout", "-qb", f"b-{bad.replace('/', '-')}", "origin/main")
            p = self._run_pr(add((bad,), bad))
            self.assertEqual((p.returncode, bad in p.stderr), (1, True), bad)

    def test_unchanged_tracked_sensitive_passes_changed_refuses(self):
        def add(rels, msg):
            for r in rels:
                (self.wt / r).parent.mkdir(parents=True, exist_ok=True); (self.wt / r).write_text(f"{msg}\n", encoding="utf-8")
            _git(self.wt, "add", "."); _git(self.wt, "commit", "-qm", msg)
            return _git(self.wt, "rev-parse", "HEAD")
        _git(self.wt, "checkout", "-q", "main")
        _git(self.wt, "update-ref", "refs/remotes/origin/main", add(("private-database.json", "docs/student-schema.json"), "base-data"))
        _git(self.wt, "checkout", "-qb", "other", "origin/main")
        p_ok = self._run_pr(add(("a.txt",), "other"))
        self.assertEqual(p_ok.returncode, 0, p_ok.stderr)
        self.assertTrue(any(e["cmd"] == "ap" for e in self._events()))
        self.out.unlink(); Path(f"{self.out}.prompt.md").unlink()
        _git(self.wt, "checkout", "-qb", "touch-schema", "origin/main")
        p_bad = self._run_pr(add(("docs/student-schema.json",), "edit-schema"))
        self.assertEqual((p_bad.returncode, "docs/student-schema.json" in p_bad.stderr), (1, True))
        self.assertFalse(any(e["cmd"] == "ap" for e in self._events()))

    def test_answer_completeness_and_fault_count(self):
        for ans in ("none for 1, 2, 3, 5, 6: ok\nfaults: 0\nnone against.\n", "FAULT 1 (question 1): a.py:1\nnone for 2, 3, 4, 5, 6: ok\nfaults: 2\nnone against.\n", "none for 1, 2, 3, 4, 5, 6: ok\nfaults: 0\n   \n", "none for 1, 2, 3, 4, 5, 6: ok\nfaults: 0\nfaults: 0\nok\n"):
            p = self._run_pr(ap_answer=ans)
            self.assertEqual((p.returncode, "not looked at:" in p.stderr, str(self.out) in p.stderr), (1, True, True), repr(ans))
            self.out.unlink(); Path(f"{self.out}.prompt.md").unlink()
        good = "### FAULT 1 (question 2): a.py:1; x; y; z\n* none for 1, 3: ok\n- **none for 4, 5, 6:** ok\nfaults: 1\nFAULT 1 (question 2) may be moot.\n"
        self.assertEqual(self._run_pr(ap_answer=good).stdout, good)

    def test_existing_out_or_sidecar_refused(self):
        self.out.parent.mkdir(parents=True, exist_ok=True)
        for suffix in ("", ".prompt.md", ".run.json", ".stream.jsonl", ".err", ".patch"):
            t = Path(f"{self.out}{suffix}"); t.write_text("old\n", encoding="utf-8")
            p = self._run_pr()
            self.assertEqual((p.returncode, str(t) in p.stderr, "another --out" in p.stderr, t.read_text(encoding="utf-8")), (1, True, True, "old\n"), suffix)
            t.unlink()
        link = Path(f"{self.out}.prompt.md"); link.symlink_to(self.root / "dangling")
        p = self._run_pr()
        self.assertEqual((p.returncode, str(link) in p.stderr), (1, True))

    def test_ignored_sensitive_before_build_dir_refused(self):
        (self.wt / ".gitignore").write_text("students/\npupil/\n", encoding="utf-8")
        _git(self.wt, "add", ".gitignore"); _git(self.wt, "commit", "-qm", "gi"); head2 = _git(self.wt, "rev-parse", "HEAD")
        for rel in ("students/target/x.csv", "pupil/node_modules/a.js"):
            full = self.wt / rel; full.parent.mkdir(parents=True, exist_ok=True); full.write_text("x\n", encoding="utf-8")
            p = self._run_pr(head2)
            self.assertEqual((p.returncode, rel in p.stderr), (1, True), rel)
            full.unlink()

    def test_hint_paths_shell_quoted(self):
        odd = self.root / "wt $x"; shutil.copytree(self.wt, odd)
        p = self._run_pr("b" * 40, wt=odd)
        self.assertEqual((p.returncode, shlex.quote(str(odd)) in p.stderr), (1, True))
        (odd / "a.txt").write_text("dirty\n", encoding="utf-8")
        p = self._run_pr(wt=odd)
        self.assertEqual((p.returncode, shlex.quote(str(odd)) in p.stderr), (1, True))

    def test_sensitive_endings_and_all_suffixes(self):
        def add(rels, msg):
            for r in rels:
                p = self.wt / r; p.parent.mkdir(parents=True, exist_ok=True); p.write_text("x\n", encoding="utf-8")
            _git(self.wt, "add", "."); _git(self.wt, "commit", "-qm", msg); return _git(self.wt, "rev-parse", "HEAD")
        code = tuple(f"src/student.{ext}" for ext in ("py", "ts", "tsx", "rs", "js", "mjs", "sh"))
        _git(self.wt, "checkout", "-qb", "code-exts", "origin/main")
        self.assertEqual(self._run_pr(add(code, "code")).returncode, 0)
        self.out.unlink(); Path(f"{self.out}.prompt.md").unlink()
        bads = ("pupils.csv.gz", "students.csv.old", *(f"student.{e}" for e in "sql dump bak yaml yml gz xz zst tar 7z md html xml".split()))
        for i, bad in enumerate(bads):
            _git(self.wt, "checkout", "-qb", f"s-{i}", "origin/main")
            p = self._run_pr(add((bad,), f"s-{i}"))
            self.assertEqual((p.returncode, bad in p.stderr, any(e["cmd"] == "ap" for e in self._events())), (1, True, False), bad)

    def test_fe_list_utf8_nonempty_and_ls_tree(self):
        for name, raw in (("bad-utf8", b'{"paths": ["\xff"]}'), ("empty-paths", b'{"paths": []}')):
            _git(self.wt, "checkout", "-qb", name, "main")
            (self.wt / "ci").mkdir(exist_ok=True); (self.wt / "ci/front-end.json").write_bytes(raw)
            _git(self.wt, "add", "."); _git(self.wt, "commit", "-qm", name)
            h = _git(self.wt, "rev-parse", "HEAD"); _git(self.wt, "update-ref", "refs/remotes/origin/main", h)
            p = self._run_pr(h)
            self.assertEqual((p.returncode, any(e["cmd"] == "ap" for e in self._events())), (1, False), name)
        gwrap = self.bin / "git"
        gwrap.write_text(f"#!/bin/sh\nfor a in \"$@\"; do [ \"$a\" = ls-tree ] && exit 128; done\nexec {shlex.quote(shutil.which('git'))} \"$@\"\n", encoding="utf-8")
        gwrap.chmod(0o755)
        try:
            _git(self.wt, "checkout", "-qb", "ls-fail", "main")
            p = self._run_pr(_git(self.wt, "rev-parse", "HEAD"))
            self.assertEqual((p.returncode, any(e["cmd"] == "ap" for e in self._events())), (1, False))
        finally:
            gwrap.unlink()

    def test_empty_or_whitespace_goal_refused(self):
        for body in ("", " \t\n\r\n"):
            self.goal.write_text(body, encoding="utf-8")
            p = self._run_pr()
            self.assertEqual((p.returncode, any(e["cmd"] == "ap" for e in self._events())), (1, False), repr(body))
            self.assertFalse(Path(f"{self.out}.prompt.md").exists())

    # spec: specs/ap/routing.md#R18
    def test_agy_pick_uses_home_and_fails_open_to_a(self):
        picker = self.root / "agy-print" / "scripts" / "agy-pick"
        picker.parent.mkdir(parents=True, exist_ok=True)
        home_b = self.root / "agy-accounts" / "b"
        home_b.mkdir(parents=True)
        # Returns account "b" with home dir: must use home (never "b") and forward AP_POLICY_FILE.
        picker.write_text(
            "#!/usr/bin/env python3\n"
            "import json, os, sys\n"
            "assert sys.argv[1:] == ['gemini-helium-high'], sys.argv[1:]\n"
            "assert os.environ.get('AGY_PICK_POLICY') == os.environ.get('AP_POLICY_FILE'), os.environ.get('AGY_PICK_POLICY')\n"
            f"print(json.dumps({{'account': 'b', 'home': {str(home_b)!r}}}))\n",
            encoding="utf-8",
        )
        picker.chmod(0o755)
        p = self._run_pr()
        self.assertEqual(p.returncode, 0, p.stderr)
        req = json.loads([e for e in self._events() if e["cmd"] == "ap"][0]["stdin"])
        self.assertEqual(req["account"], str(home_b))
        self.assertEqual(req["host"], "pc")

        # Malformed (newline, NUL) or missing directory home fails open to account "a".
        for bad_home in (f"{home_b}\n", f"{home_b}\x00x", str(self.root / "missing-home")):
            self.out.unlink()
            Path(f"{self.out}.prompt.md").unlink()
            picker.write_text(
                "#!/usr/bin/env python3\n"
                "import json\n"
                f"print(json.dumps({{'status': 'ok', 'account': 'b', 'home': {bad_home!r}}}))\n",
                encoding="utf-8",
            )
            picker.chmod(0o755)
            pb = self._run_pr()
            self.assertEqual(pb.returncode, 0, pb.stderr)
            reqb = json.loads([e for e in self._events() if e["cmd"] == "ap"][0]["stdin"])
            self.assertEqual(reqb["account"], "/root/.agy-accounts/a", repr(bad_home))
            self.assertEqual(reqb["host"], "pc")

        # Exit 3 (exhausted) still fails open to /root/.agy-accounts/a and never blocks host "pc".
        self.out.unlink()
        Path(f"{self.out}.prompt.md").unlink()
        picker.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "print(json.dumps({'status': 'exhausted'}))\n"
            "sys.exit(3)\n",
            encoding="utf-8",
        )
        picker.chmod(0o755)
        p2 = self._run_pr()
        self.assertEqual(p2.returncode, 0, p2.stderr)
        req2 = json.loads([e for e in self._events() if e["cmd"] == "ap"][0]["stdin"])
        self.assertEqual(req2["account"], "/root/.agy-accounts/a")
        self.assertEqual(req2["host"], "pc")


if __name__ == "__main__":
    unittest.main()
