"""Tests of scripts/ap-pupil-texts and deploy/ap-pupil-texts.{service,timer}."""
import json, os, stat, subprocess, sys, tempfile, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT, DEPLOY = REPO / "scripts" / "ap-pupil-texts", REPO / "deploy"
FAKE_GH = """#!/usr/bin/env python3
import json, os, sys
d = os.environ["FAKE_DIR"]
open(d + "/calls.log", "a").write(json.dumps(sys.argv[1:]) + "\\n")
fx = json.load(open(d + "/fx.json"))
if "per_endpoint" in fx:
    for key, spec in fx["per_endpoint"].items():
        if key in sys.argv[-1]:
            if spec.get("stderr"): sys.stderr.write(spec["stderr"])
            if spec.get("exit", 0): sys.exit(spec["exit"])
            if "raw_hex" in spec: sys.stdout.buffer.write(bytes.fromhex(spec["raw_hex"])); sys.exit(0)
            print(json.dumps(spec.get("pages", [[]]))); sys.exit(0)
if "stderr_hex" in fx: sys.stderr.buffer.write(bytes.fromhex(fx["stderr_hex"]))
if fx.get("stderr"): sys.stderr.write(fx["stderr"])
if fx.get("exit", 0): sys.exit(fx["exit"])
if "raw_hex" in fx: sys.stdout.buffer.write(bytes.fromhex(fx["raw_hex"])); sys.exit(0)
if "raw" in fx: sys.stdout.write(fx["raw"]); sys.exit(0)
if "pages" in fx: print(json.dumps(fx["pages"])); sys.exit(0)
for key, pages in fx.get("data", {}).items():
    if key in sys.argv[-1]: print(json.dumps(pages)); sys.exit(0)
print("[[]]")
"""


class PupilTextsTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        (self.dir / "bin").mkdir()
        gh = self.dir / "bin" / "gh"
        gh.write_text(FAKE_GH, encoding="utf-8")
        gh.chmod(gh.stat().st_mode | stat.S_IEXEC)
        self.roster, self.second = self.dir / "roster.json", self.dir / "roster-studio.json"
        self.repos, self.state = self.dir / "repositories.json", self.dir / "state" / "state.json"
        self.roster.write_text(json.dumps([{"student_name": "Zelda Quillfeather", "student_id": 90817}]), encoding="utf-8")
        self.second.write_text(json.dumps([{"student_name": "철수"}, {"student_name": "Qexel Vorn"}]), encoding="utf-8")
        self.repos.write_text(json.dumps({"visibility": {"org/pub-a": "public", "org/priv-b": "private"}}), encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def run_cmd(self, fx, extra=()):
        (self.dir / "fx.json").write_text(json.dumps(fx), encoding="utf-8")
        env = {**os.environ, "PATH": f"{self.dir / 'bin'}:{os.environ['PATH']}", "FAKE_DIR": str(self.dir)}
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), "--repositories", str(self.repos),
             "--roster", str(self.roster), "--state", str(self.state), *extra],
            capture_output=True, text=True, env=env,
        )

    def seed_state(self):
        self.state.parent.mkdir(parents=True, exist_ok=True)
        old = '{"since":"2026-01-01T00:00:00Z"}\n'
        self.state.write_text(old, encoding="utf-8")
        return old

    def calls(self):
        p = self.dir / "calls.log"
        return [json.loads(line) for line in p.read_text(encoding="utf-8").splitlines()] if p.exists() else []

    def test_clean_first_and_second_run_with_since_and_public_only(self):
        fx = {"data": {
            "org/pub-a/issues?": [[{"number": 1, "title": "clean", "body": "ok"}], [{"number": 2, "title": "pr", "body": None, "pull_request": {}}]],
            "org/pub-a/issues/comments?": [[{"id": 10, "html_url": "https://github.com/org/pub-a/issues/1#issuecomment-10", "body": "김철수"}]],
            "org/pub-a/pulls/comments?": [[{"id": 20, "html_url": "https://github.com/org/pub-a/pull/2#discussion_r20", "body": "ok"}]],
        }}
        r1 = self.run_cmd(fx)
        self.assertEqual(r1.returncode, 0, r1.stdout + r1.stderr)
        self.assertEqual(json.loads(r1.stdout), {"ok": True, "counts": {"issues": 2, "issue_comments": 1, "review_comments": 1}})
        c1 = self.calls()
        self.assertTrue(len(c1) == 3 and all("org/pub-a" in c[-1] and "since=" not in c[-1] and "--paginate" in c for c in c1))
        since = json.loads(self.state.read_text(encoding="utf-8"))["since"]
        (self.dir / "calls.log").unlink()
        self.assertEqual(self.run_cmd({"data": {}}).returncode, 0)
        self.assertTrue(all(f"since={since}" in c[-1] for c in self.calls()))

    def test_hits_across_kinds_no_leak_and_state_unmoved(self):
        old = self.seed_state()
        fx = {"data": {
            "org/pub-a/issues?": [[{"number": 7, "title": "Zelda Quillfeather title", "body": "clean"},
                                   {"number": 8, "title": "clean", "body": "id 90817", "pull_request": {}}]],
            "org/pub-a/issues/comments?": [[{"id": 11, "html_url": "https://github.com/org/pub-a/issues/7#issuecomment-11", "body": "hi 철수"}]],
            "org/pub-a/pulls/comments?": [[{"id": 22, "html_url": "https://github.com/org/pub-a/pull/8#discussion_r22", "body": "Qexel Vorn"}]],
        }}
        r = self.run_cmd(fx)
        self.assertEqual(r.returncode, 1)
        self.assertEqual(len(r.stdout.strip().splitlines()), 1)
        self.assertEqual(json.loads(r.stdout)["hits"], [
            {"repo": "org/pub-a", "kind": "issue", "number": 7},
            {"repo": "org/pub-a", "kind": "pull_request", "number": 8},
            {"repo": "org/pub-a", "kind": "issue_comment", "url": "https://github.com/org/pub-a/issues/7#issuecomment-11"},
            {"repo": "org/pub-a", "kind": "review_comment", "url": "https://github.com/org/pub-a/pull/8#discussion_r22"},
        ])
        for secret in ("Zelda Quillfeather", "90817", "철수", "Qexel Vorn", "title"):
            self.assertNotIn(secret, r.stdout + r.stderr)
        self.assertEqual(self.state.read_text(encoding="utf-8"), old)

    def test_first_roster_matches_after_hangul(self):
        self.roster.write_text(json.dumps([{"student_name": "철수"}]), encoding="utf-8")
        self.second.unlink()
        r = self.run_cmd({"data": {"org/pub-a/issues?": [[{"number": 3, "title": "김철수", "body": ""}]]}})
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(r.stdout)["hits"], [{"repo": "org/pub-a", "kind": "issue", "number": 3}])

    def test_failures_never_clean_and_never_move_state(self):
        old = self.seed_state()
        for fx in (
            {"exit": 1}, {"exit": 1, "stderr": "API rate limit exceeded"}, {"stderr": "rate limit reached"},
            {"raw": "[[{" }, {"pages": {"message": "not a list"}}, {"pages": [{"message": "page not a list"}]},
            {"pages": []}, {"pages": [["not-a-dict"]]},
            {"data": {"org/pub-a/issues?": [[{"number": 1, "title": 123, "body": ""}]]}},
        ):
            r = self.run_cmd(fx)
            self.assertEqual(r.returncode, 1)
            self.assertFalse(json.loads(r.stdout)["ok"])
            self.assertEqual(self.state.read_text(encoding="utf-8"), old)

    def test_unreadable_or_empty_roster_and_bad_state(self):
        old = self.seed_state()
        for content in ("[]", "not-json", "[{}]", '{"student_name":"ab"}'):
            self.roster.write_text(content, encoding="utf-8")
            r = self.run_cmd({"data": {}})
            self.assertEqual((r.returncode, json.loads(r.stdout)["error"]), (1, "roster_unreadable"))
            self.assertEqual(self.state.read_text(encoding="utf-8"), old)
        self.roster.write_text('[{"student_name":"Zelda Quillfeather"}]', encoding="utf-8")
        self.second.write_text("[]", encoding="utf-8")
        self.assertEqual(json.loads(self.run_cmd({"data": {}}).stdout)["error"], "second_roster_unreadable")
        self.assertEqual(json.loads(self.run_cmd({"data": {}}, ["--second-roster", str(self.dir / "missing.json")]).stdout)["error"], "second_roster_unreadable")
        self.second.unlink()
        self.state.write_text("{bad", encoding="utf-8")
        self.assertEqual(json.loads(self.run_cmd({"data": {}}).stdout)["error"], "state_unreadable")

    def test_missing_or_null_required_fields_fail_and_keep_state(self):
        old = self.seed_state()
        for ep, item in (
            ("org/pub-a/issues?", {"number": 1, "body": "ok"}),
            ("org/pub-a/issues?", {"number": 1, "title": None, "body": "ok"}),
            ("org/pub-a/issues?", {"number": 1, "title": "clean"}),
            ("org/pub-a/issues/comments?", {"id": 10}),
            ("org/pub-a/issues/comments?", {"id": 10, "body": None}),
            ("org/pub-a/pulls/comments?", {"id": 20}),
            ("org/pub-a/pulls/comments?", {"id": 20, "body": None}),
        ):
            r = self.run_cmd({"data": {ep: [[item]]}})
            self.assertEqual(r.returncode, 1, f"{ep} {item}: {r.stdout} {r.stderr}")
            self.assertEqual(json.loads(r.stdout)["error"], "gh_item_bad_field")
            self.assertEqual(self.state.read_text(encoding="utf-8"), old)

    def test_non_utf8_gh_output_fails_with_json(self):
        old = self.seed_state()
        for fx in (
            {"raw_hex": "fffe"},
            {"exit": 1, "stderr_hex": "fffe"},
            {"exit": 1, "stderr_hex": "fffe2072617465206c696d6974"},
        ):
            r = self.run_cmd(fx)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout)
            self.assertFalse(out["ok"])
            self.assertIn("error", out)
            if "72617465" in fx.get("stderr_hex", ""):
                self.assertEqual(out["error"], "gh_rate_limited")
            self.assertEqual(self.state.read_text(encoding="utf-8"), old)

    def test_later_error_preserves_earlier_hits(self):
        old = self.seed_state()
        self.repos.write_text(json.dumps({"visibility": {"org/pub-a": "public", "org/pub-b": "public"}}), encoding="utf-8")
        fx = {"per_endpoint": {
            "org/pub-a/issues?": {"pages": [[{"number": 5, "title": "Zelda Quillfeather", "body": "ok"}]]},
            "org/pub-b/issues?": {"exit": 1, "stderr": "API rate limit exceeded"},
        }}
        r = self.run_cmd(fx)
        self.assertEqual(r.returncode, 1)
        out = json.loads(r.stdout)
        self.assertFalse(out["ok"])
        self.assertEqual(out["error"], "gh_rate_limited")
        self.assertEqual(out["hits"], [{"repo": "org/pub-a", "kind": "issue", "number": 5}])
        self.assertNotIn("Zelda Quillfeather", r.stdout + r.stderr)
        self.assertEqual(self.state.read_text(encoding="utf-8"), old)

    def test_state_enotdir_fails_before_gh_calls(self):
        not_a_dir = self.dir / "not-a-dir"
        not_a_dir.write_text("file", encoding="utf-8")
        self.state = not_a_dir / "state.json"
        r = self.run_cmd({"data": {}})
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(r.stdout)["error"], "state_unreadable")
        self.assertEqual(self.calls(), [])

    def test_units_and_readme(self):
        import re
        svc = (DEPLOY / "ap-pupil-texts.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-pupil-texts.timer").read_text(encoding="utf-8")
        readme = (DEPLOY / "README.md").read_text(encoding="utf-8")
        self.assertIn("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pupil-texts", svc)
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        self.assertIn("StateDirectory=agent-platform/pupil-texts", svc)
        self.assertIn("OnCalendar=*-*-* *:23:10 UTC", tmr)
        self.assertIn("ap-pupil-texts.service", readme)
        self.assertIn("no `since`", readme)
        repos_cfg = json.loads((REPO / "github" / "repositories.json").read_text(encoding="utf-8"))
        n_public = sum(1 for v in repos_cfg["visibility"].values() if v == "public")
        per_call = int(re.search(r"timeout=(\d+)", SCRIPT.read_text(encoding="utf-8")).group(1))
        unit_timeout = int(re.search(r"(?m)^TimeoutStartSec=(\d+)$", svc).group(1))
        self.assertGreater(unit_timeout, n_public * 3 * per_call)


if __name__ == "__main__":
    unittest.main()
