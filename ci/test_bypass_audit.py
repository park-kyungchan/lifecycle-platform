#!/usr/bin/env python3
"""Offline tests of scripts/ap-bypass-audit (one security finding per ruleset bypass on main) and of its unit files
deploy/ap-bypass-audit.{service,timer}. A fake gh and a fake ont (both Python programs on PATH) stand for GitHub and the
store: the fake gh answers from a JSON file of invented rule suites and logs its arguments, the fake ont keeps the
findings it was applied in a JSON file, answers get from it and already_applied for a repeated request id. All values
are invented. spec: specs/ap/watch.md#R55"""
import importlib.machinery
import importlib.util
import io
import json
import os
import stat
import tempfile
import unittest
from contextlib import redirect_stdout
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-bypass-audit"
loader = importlib.machinery.SourceFileLoader("ap_bypass_audit", str(SCRIPT))
spec = importlib.util.spec_from_loader("ap_bypass_audit", loader)
audit = importlib.util.module_from_spec(spec)
loader.exec_module(audit)

REPO = "park-kyungchan/academy-platform"
SUITES = [
    {"id": 101, "ref": "refs/heads/main", "actor_name": "invented-actor", "pushed_at": "2040-02-10T11:00:00Z", "result": "bypass"},
    {"id": 102, "ref": "refs/heads/main", "actor_name": "invented-actor", "pushed_at": "2040-02-10T11:05:00Z", "result": "pass"},
    {"id": 103, "ref": "refs/heads/main", "actor_name": "other\x07actor", "pushed_at": "2040-02-10T11:10:00Z", "result": "fail"},
    {"id": 104, "ref": "refs/heads/main", "actor_name": "invented-actor", "pushed_at": "2040-02-10T11:15:00Z", "result": "bypass"},
]
DETAIL = {"rule_evaluations": [
    {"rule_type": "pull_request", "result": "fail", "rule_source": {"type": "ruleset", "name": "main-pull-request"}},
    {"rule_type": "required_status_checks", "result": "pass", "rule_source": {"type": "ruleset", "name": "main-checks"}},
    {"rule_type": "required_status_checks", "result": "fail", "rule_source": {"type": "ruleset", "name": "main-checks"}}]}

FAKE_GH = """#!/usr/bin/env python3
import json, os, sys
d = os.environ["FAKE_DIR"]
open(d + "/gh.log", "a").write(json.dumps(sys.argv[1:]) + "\\n")
path = sys.argv[-1]
fx = json.load(open(d + "/gh.json"))
if "unreadable" in fx and fx["unreadable"] in path:
    sys.exit(1)
if "rule-suites?" in path:
    assert "--paginate" in sys.argv and "--slurp" in sys.argv and "ref=refs/heads/main&time_period=day" in path, sys.argv
    print(json.dumps([fx["suites"]]))
else:
    print(json.dumps(fx["detail"]))
"""
FAKE_ONT = """#!/usr/bin/env python3
import json, os, sys
d = os.environ["FAKE_DIR"]
store = json.load(open(d + "/store.json"))
body = json.load(sys.stdin)
open(d + "/ont.log", "a").write(json.dumps({"argv": sys.argv[1:], "role": os.environ.get("ONT_ROLE"), "body": body}) + "\\n")
if sys.argv[1] == "get":
    key = body["id"]["native_key"]
    print(json.dumps({"status": "ok", "result": {"objects": [{"id": key}] if key in store["findings"] else []}}))
elif sys.argv[1:3] == ["action", "apply"]:
    if os.environ.get("FAKE_ONT_FAIL"):
        print(json.dumps({"status": "refused", "code": "not_granted"}))
        sys.exit(2)
    rid = body["request_id"]
    outcome = "already_applied" if rid in store["requests"] else "applied"
    store["requests"].append(rid)
    store["findings"][body["parameters"]["finding"]["native_key"]] = body["parameters"]
    json.dump(store, open(d + "/store.json", "w"))
    print(json.dumps({"status": "ok", "result": {"outcome": outcome}}))
else:
    sys.exit(3)
"""


def fake_bin(directory, name, text):
    path = Path(directory) / name
    path.write_text(text, encoding="utf-8")
    path.chmod(path.stat().st_mode | stat.S_IEXEC)


class WithFakes(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.dir = Path(self.tmp.name)
        self.bin = self.dir / "bin"
        self.bin.mkdir()
        fake_bin(self.bin, "gh", FAKE_GH)
        fake_bin(self.bin, "ont", FAKE_ONT)
        self.old = {k: os.environ.get(k) for k in ("PATH", "FAKE_DIR", "FAKE_ONT_FAIL", "ONT_ROLE")}
        os.environ["PATH"] = str(self.bin) + os.pathsep + os.environ["PATH"]
        os.environ["FAKE_DIR"] = str(self.dir)
        os.environ["ONT_ROLE"] = "implementer"
        os.environ.pop("FAKE_ONT_FAIL", None)
        self.gh({"suites": SUITES, "detail": DETAIL})
        (self.dir / "store.json").write_text(json.dumps({"findings": {}, "requests": []}))

    def tearDown(self):
        for k, v in self.old.items():
            if v is None:
                os.environ.pop(k, None)
            else:
                os.environ[k] = v
        self.tmp.cleanup()

    def gh(self, fixture):
        (self.dir / "gh.json").write_text(json.dumps(fixture))

    def store(self):
        return json.loads((self.dir / "store.json").read_text())

    def ont_calls(self):
        p = self.dir / "ont.log"
        return [json.loads(x) for x in p.read_text().splitlines()] if p.exists() else []

    def run_main(self, *argv):
        buf = io.StringIO()
        with redirect_stdout(buf):
            code = audit.main(list(argv))
        return code, json.loads(buf.getvalue())


class Audit(WithFakes):
    def test_each_bypass_opens_one_security_finding_and_a_pass_or_fail_opens_none(self):
        code, out = self.run_main("--repo", REPO)
        self.assertEqual(code, 0)
        self.assertEqual(out["repos"][REPO], {"bypasses": 2, "opened": 2, "seen": 0})
        self.assertEqual(out["failed"], [])
        findings = self.store()["findings"]
        self.assertEqual(sorted(findings), ["bypass-academy-platform-101", "bypass-academy-platform-104"])
        p = findings["bypass-academy-platform-101"]
        self.assertEqual((p["kind"], p["severity"], p["detector"]), ("security", "act", "watch:bypass-audit"))
        for part in (REPO, "refs/heads/main", "invented-actor", "2040-02-10T11:00:00Z", "pull_request (ruleset main-pull-request)",
                     "required_status_checks (ruleset main-checks)"):
            self.assertIn(part, p["summary"])
        self.assertNotIn("required_status_checks (ruleset main-checks), required_status_checks", p["summary"])
        self.assertEqual(p["evidence"], "https://github.com/%s/rule-suites/101" % REPO)
        self.assertLessEqual(len(p["summary"].encode()), 600)

    def test_the_request_claims_role_watch_and_drops_ont_role(self):
        self.run_main("--repo", REPO)
        applies = [c for c in self.ont_calls() if c["argv"] == ["action", "apply"]]
        self.assertEqual(len(applies), 2)
        for c in self.ont_calls():
            self.assertIsNone(c["role"])
        body = applies[0]["body"]
        self.assertEqual((body["action_type"], body["role"], body["request_id"]), ("open_finding", "watch", "bypass-academy-platform-101"))

    def test_a_rerun_is_idempotent_and_a_closed_finding_is_not_opened_again(self):
        self.run_main("--repo", REPO)
        before = [c for c in self.ont_calls() if c["argv"] == ["action", "apply"]]
        code, out = self.run_main("--repo", REPO)
        self.assertEqual((code, out["repos"][REPO]), (0, {"bypasses": 2, "opened": 0, "seen": 2}))
        self.assertEqual([c for c in self.ont_calls() if c["argv"] == ["action", "apply"]], before)

    def test_a_repeated_request_id_that_the_store_answers_already_applied_counts_as_seen(self):
        (self.dir / "store.json").write_text(json.dumps({"findings": {}, "requests": ["bypass-academy-platform-101"]}))
        code, out = self.run_main("--repo", REPO)
        self.assertEqual((code, out["repos"][REPO]), (0, {"bypasses": 2, "opened": 1, "seen": 1}))

    def test_a_new_bypass_opens_only_the_new_finding(self):
        self.run_main("--repo", REPO)
        self.gh({"suites": SUITES + [{"id": 105, "ref": "refs/heads/main", "actor_name": "a", "pushed_at": "t", "result": "bypass"}], "detail": DETAIL})
        _, out = self.run_main("--repo", REPO)
        self.assertEqual(out["repos"][REPO], {"bypasses": 3, "opened": 1, "seen": 2})
        self.assertIn("bypass-academy-platform-105", self.store()["findings"])

    def test_the_three_repositories_are_read_by_default_with_the_read_only_api_of_the_last_day(self):
        code, out = self.run_main()
        self.assertEqual(code, 0)
        self.assertEqual(sorted(out["repos"]), sorted(audit.REPOS))
        self.assertEqual(sorted(r.split("/")[1] for r in audit.REPOS), ["academy-platform", "lifecycle-corpus", "lifecycle-platform"])
        calls = [json.loads(x) for x in (self.dir / "gh.log").read_text().splitlines()]
        lists = [c for c in calls if "rule-suites?" in c[-1]]
        self.assertEqual(len(lists), 3)
        for c in calls:
            self.assertEqual(c[0], "api")
            self.assertNotIn("-X", c)
            self.assertNotIn("--method", c)
            self.assertNotIn("--input", c)
        self.assertIn("repos/park-kyungchan/lifecycle-corpus/rulesets/rule-suites?ref=refs/heads/main&time_period=day&per_page=100", [c[-1] for c in lists])

    def test_an_unreadable_detail_still_opens_the_finding_with_an_unknown_rule(self):
        self.gh({"suites": SUITES, "detail": {}, "unreadable": "rule-suites/104"})
        code, out = self.run_main("--repo", REPO)
        self.assertEqual((code, out["repos"][REPO]["opened"]), (0, 2))
        self.assertIn("rule failed: unknown", self.store()["findings"]["bypass-academy-platform-104"]["summary"])

    def test_an_unreadable_repository_fails_the_run_but_not_the_other_repositories(self):
        self.gh({"suites": SUITES, "detail": DETAIL, "unreadable": "lifecycle-corpus/rulesets/rule-suites?"})
        code, out = self.run_main()
        self.assertEqual(code, 1)
        self.assertEqual(out["failed"], [{"repo": "park-kyungchan/lifecycle-corpus", "reason": "gh_unreadable"}])
        self.assertIn("bypass-academy-platform-101", self.store()["findings"])

    def test_a_refused_apply_is_named_and_fails_the_run(self):
        os.environ["FAKE_ONT_FAIL"] = "1"
        code, out = self.run_main("--repo", REPO)
        self.assertEqual(code, 1)
        self.assertEqual(out["failed"], [{"repo": REPO, "id": 101, "reason": "not_granted"}, {"repo": REPO, "id": 104, "reason": "not_granted"}])

    def test_no_gh_at_all_is_no_traceback(self):
        (self.bin / "gh").unlink()
        os.environ["PATH"] = str(self.bin)
        code, out = self.run_main("--repo", REPO)
        self.assertEqual((code, out["failed"]), (1, [{"repo": REPO, "reason": "gh_unreadable"}]))

    def test_text_from_github_is_printable_and_bounded(self):
        s = {"id": 7, "ref": "refs/heads/main", "actor_name": "x\x07\n" + "y" * 500, "pushed_at": "t", "result": "bypass"}
        p = audit.request_of(REPO, s, "r" * 900)["parameters"]
        self.assertLessEqual(len(p["summary"].encode()), 600)
        self.assertTrue(all(32 <= ord(c) < 127 for c in p["summary"]))


class Units(unittest.TestCase):
    def test_unit_files_run_the_script_as_role_watch_every_hour(self):
        service = (REPO_ROOT / "deploy" / "ap-bypass-audit.service").read_text()
        timer = (REPO_ROOT / "deploy" / "ap-bypass-audit.timer").read_text()
        self.assertIn("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-bypass-audit", service)
        self.assertIn("Environment=ONT_ROLE=watch", service)
        self.assertIn("Environment=HOME=/root", service)
        self.assertIn("Type=oneshot", service)
        self.assertIn("OnCalendar=*-*-* *:11:25 UTC", timer)
        self.assertIn("WantedBy=timers.target", timer)
        readme = (REPO_ROOT / "deploy" / "README.md").read_text()
        self.assertIn("ap-bypass-audit.service", readme)
        self.assertIn("ap-bypass-audit.timer", readme)

    def test_the_spec_names_the_script_and_the_finding_form(self):
        spec_text = (REPO_ROOT / "specs" / "ap" / "watch.md").read_text()
        self.assertIn("scripts/ap-bypass-audit", spec_text)
        self.assertIn("bypass-<repo name>-<rule suite id>", spec_text)


if __name__ == "__main__":
    unittest.main()
