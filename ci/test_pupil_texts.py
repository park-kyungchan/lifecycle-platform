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
        self.repos = self.dir / "repositories.json"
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
             "--roster", str(self.roster), *extra],
            capture_output=True, text=True, env=env,
        )

    def calls(self):
        p = self.dir / "calls.log"
        return [json.loads(line) for line in p.read_text(encoding="utf-8").splitlines()] if p.exists() else []

    def test_clean_runs_read_all_without_since_and_public_only(self):
        fx = {"data": {
            "org/pub-a/issues?": [[{"number": 1, "title": "clean", "body": "ok"}], [{"number": 2, "title": "pr", "body": None, "pull_request": {}}]],
            "org/pub-a/issues/comments?": [[{"id": 10, "html_url": "https://github.com/org/pub-a/issues/1#issuecomment-10", "body": "김철수"}]],
            "org/pub-a/pulls/comments?": [[{"id": 20, "html_url": "https://github.com/org/pub-a/pull/2#discussion_r20", "body": "ok"}]],
        }}
        for _ in range(2):
            r = self.run_cmd(fx)
            self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            self.assertEqual(json.loads(r.stdout), {"ok": True, "counts": {"issues": 2, "issue_comments": 1, "review_comments": 1}})
        c = self.calls()
        self.assertTrue(len(c) == 6 and all("org/pub-a" in x[-1] and "since=" not in x[-1] and "--paginate" in x for x in c))

    def test_hits_across_kinds_no_leak(self):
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

    def test_first_roster_matches_after_hangul(self):
        self.roster.write_text(json.dumps([{"student_name": "철수"}]), encoding="utf-8")
        self.second.unlink()
        r = self.run_cmd({"data": {"org/pub-a/issues?": [[{"number": 3, "title": "김철수", "body": ""}]]}})
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(r.stdout)["hits"], [{"repo": "org/pub-a", "kind": "issue", "number": 3}])

    def test_every_roster_file_is_read_with_the_word_start_rule(self):
        self.second.unlink()
        (self.dir / "roster-lms.json").write_text(json.dumps([{"student_name": "가상셋째"}]), encoding="utf-8")
        (self.dir / "roster-later.json").write_text(json.dumps([{"student_name": "Quorra Later"}]), encoding="utf-8")
        (self.dir / "notes.json").write_text("not a roster", encoding="utf-8")
        for text, rc in (("머가상셋째", 0), ("오늘 가상셋째", 1), ("Quorra Later", 1)):
            r = self.run_cmd({"data": {"org/pub-a/issues?": [[{"number": 4, "title": "ok", "body": text}]]}})
            self.assertEqual(r.returncode, rc, r.stdout + r.stderr)
            self.assertNotIn(text, r.stdout + r.stderr)
        self.assertEqual(json.loads(r.stdout)["hits"], [{"repo": "org/pub-a", "kind": "issue", "number": 4}])
        (self.dir / "roster-lms.json").write_text("{broken", encoding="utf-8")
        self.assertEqual(json.loads(self.run_cmd({"data": {}}).stdout)["error"], "second_roster_unreadable")

    def test_forms_of_keys_and_personal_numbers(self):
        # Invented and in parts: no Korean mobile number has a middle part that begins with 0.
        mobile, key = "010-" + "0283-5163", "s" + "k-" + "q7Rz2Lx9" * 5
        fx = {"data": {
            "org/pub-a/issues?": [[{"number": 1, "title": "ok", "body": "line\ncall " + mobile},
                                   {"number": 2, "title": "010-1234-5678", "body": "010-0000-0000", "pull_request": {}}]],
            "org/pub-a/issues/comments?": [[{"id": 11, "html_url": "https://github.com/org/pub-a/issues/1#issuecomment-11", "body": key}]],
        }}
        r = self.run_cmd(fx)
        self.assertEqual(r.returncode, 1)
        self.assertEqual(json.loads(r.stdout)["hits"], [
            {"repo": "org/pub-a", "kind": "issue", "form": "kr_mobile", "number": 1},
            {"repo": "org/pub-a", "kind": "issue_comment", "form": "model_key",
             "url": "https://github.com/org/pub-a/issues/1#issuecomment-11"},
        ])
        for value in (mobile, key):
            self.assertNotIn(value, r.stdout + r.stderr)

    def test_failures_never_clean(self):
        for fx in (
            {"exit": 1}, {"exit": 1, "stderr": "API rate limit exceeded"}, {"stderr": "rate limit reached"},
            {"raw": "[[{" }, {"pages": {"message": "not a list"}}, {"pages": [{"message": "page not a list"}]},
            {"pages": []}, {"pages": [["not-a-dict"]]},
            {"data": {"org/pub-a/issues?": [[{"number": 1, "title": 123, "body": ""}]]}},
        ):
            r = self.run_cmd(fx)
            self.assertEqual(r.returncode, 1)
            out = json.loads(r.stdout)
            self.assertFalse(out["ok"])
            self.assertTrue(out["errors"])

    def test_unreadable_or_empty_roster(self):
        for content in ("[]", "not-json", "[{}]", '{"student_name":"ab"}'):
            self.roster.write_text(content, encoding="utf-8")
            r = self.run_cmd({"data": {}})
            self.assertEqual((r.returncode, json.loads(r.stdout)["error"]), (1, "roster_unreadable"))
        self.roster.write_text('[{"student_name":"Zelda Quillfeather"}]', encoding="utf-8")
        self.second.write_text("[]", encoding="utf-8")
        self.assertEqual(json.loads(self.run_cmd({"data": {}}).stdout)["error"], "second_roster_unreadable")
        self.assertEqual(json.loads(self.run_cmd({"data": {}}, ["--second-roster", str(self.dir / "missing.json")]).stdout)["error"], "second_roster_unreadable")

    def test_missing_or_null_required_fields_fail(self):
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
            self.assertEqual(json.loads(r.stdout)["errors"], [{"repo": "org/pub-a", "error": "gh_item_bad_field"}])

    def test_non_utf8_gh_output_fails_with_json(self):
        for fx in (
            {"raw_hex": "fffe"},
            {"exit": 1, "stderr_hex": "fffe"},
            {"exit": 1, "stderr_hex": "fffe2072617465206c696d6974"},
        ):
            r = self.run_cmd(fx)
            self.assertEqual(r.returncode, 1, r.stdout + r.stderr)
            out = json.loads(r.stdout)
            self.assertFalse(out["ok"])
            self.assertEqual(len(out["errors"]), 1)
            if "72617465" in fx.get("stderr_hex", ""):
                self.assertEqual(out["errors"], [{"repo": "org/pub-a", "error": "gh_rate_limited"}])

    def test_failed_repo_does_not_stop_others_and_keeps_hits(self):
        self.repos.write_text(json.dumps({"visibility": {"org/pub-a": "public", "org/pub-b": "public"}}), encoding="utf-8")
        fx = {"per_endpoint": {
            "org/pub-a/issues?": {"exit": 1, "stderr": "API rate limit exceeded"},
            "org/pub-b/issues?": {"pages": [[{"number": 5, "title": "Zelda Quillfeather", "body": "ok"}]]},
        }}
        r = self.run_cmd(fx)
        self.assertEqual(r.returncode, 1)
        out = json.loads(r.stdout)
        self.assertFalse(out["ok"])
        self.assertEqual(out["errors"], [{"repo": "org/pub-a", "error": "gh_rate_limited"}])
        self.assertEqual(out["hits"], [{"repo": "org/pub-b", "kind": "issue", "number": 5}])
        self.assertEqual(out["counts"], {"issues": 1, "issue_comments": 0, "review_comments": 0})
        self.assertNotIn("Zelda Quillfeather", r.stdout + r.stderr)

    def test_units_and_readme(self):
        import re
        svc = (DEPLOY / "ap-pupil-texts.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-pupil-texts.timer").read_text(encoding="utf-8")
        readme = (DEPLOY / "README.md").read_text(encoding="utf-8")
        self.assertIn("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pupil-texts", svc)
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        self.assertNotIn("StateDirectory", svc)
        self.assertNotIn("ReadWritePaths", svc)
        self.assertIn("OnCalendar=*-*-* *:23:10 UTC", tmr)
        self.assertIn("ap-pupil-texts.service", readme)
        self.assertNotIn("pupil-texts/state.json", readme)
        for gap in ("bodies of reviews", "commit comments", "releases", "labels", "archived repositories"):
            self.assertIn(gap, readme)
        per_call = int(re.search(r"timeout=(\d+)", SCRIPT.read_text(encoding="utf-8")).group(1))
        unit_timeout = int(re.search(r"(?m)^TimeoutStartSec=(\d+)$", svc).group(1))
        self.assertEqual(per_call, 300)
        self.assertEqual(unit_timeout, 900)


if __name__ == "__main__":
    unittest.main()
