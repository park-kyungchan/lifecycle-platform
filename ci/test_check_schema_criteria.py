import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-schema-criteria.py")
GIT_ENV = {
    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
    "HOME": "/nonexistent",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


def make_schema(actions):
    return {
        "format": "ontology-schema/v1",
        "domain": "fixture",
        "object_types": {"box": {"properties": {"label": {"type": "string"}}}},
        "action_types": actions,
    }


class CheckSchemaCriteriaTest(unittest.TestCase):
    def make_repo(self, schema, tests_text="", rehearsal_text="", allowlist=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "ontology").mkdir()
        (root / "crates/ap/tests").mkdir(parents=True)
        (root / "ontology/work.schema.json").write_text(json.dumps(schema), encoding="utf-8")
        if tests_text:
            (root / "crates/ap/tests/sample.rs").write_text(tests_text, encoding="utf-8")
        if rehearsal_text:
            (root / "ontology/rehearsal.sh").write_text(rehearsal_text, encoding="utf-8")
        if allowlist is not None:
            (root / "allow.json").write_text(json.dumps(allowlist), encoding="utf-8")
        return root

    def run_script(self, root, *args):
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *args, str(root)],
            capture_output=True,
            text=True,
            env=GIT_ENV,
        )
        return done.returncode, done.stdout.splitlines(), done.stderr

    def test_new_action_with_criteria_and_code_test_passes(self):
        base = make_schema({})
        curr = make_schema({
            "create_box": {
                "rules": [{"create_object": "box", "set": {"label": "$l"}}],
                "submission_criteria": [{"code": "box_label_empty", "all": []}],
            }
        })
        root = self.make_repo(curr, tests_text='// CreateBox\nassert_eq!(code, "box_label_empty");\n')
        base_path = root / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")
        code, lines, err = self.run_script(root, "--base-schema", str(base_path))
        self.assertEqual((code, err), (0, ""), lines)
        self.assertEqual(lines[-1], "schema-criteria: 1 checked, 0 waived, 0 errors")

    def test_code_without_action_name_fails_refusal_test_check(self):
        base = make_schema({})
        curr = make_schema({
            "create_box": {
                "rules": [{"create_object": "box", "set": {"label": "$l"}}],
                "submission_criteria": [{"code": "box_label_empty", "all": []}],
            }
        })
        root = self.make_repo(curr, tests_text='assert_eq!(code, "box_label_empty");\n')
        base_path = root / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")
        code, lines, err = self.run_script(root, "--base-schema", str(base_path))
        self.assertEqual((code, err), (1, ""), lines)
        self.assertIn("missing_refusal_test create_box", lines)

    def test_allowlist_requires_reason_and_owner(self):
        curr = make_schema({"waived_action": {"rules": [{"create_object": "box", "set": {}}]}})
        root = self.make_repo(curr, allowlist={"waivers": [{"action": "waived_action"}]})
        code, _, err = self.run_script(root, "--allowlist", str(root / "allow.json"))
        self.assertEqual(code, 2, err)

    def test_new_action_missing_criteria_and_test_fails(self):
        base = make_schema({})
        curr = make_schema({
            "open_box": {
                "rules": [{"modify_object": "box", "set": {"label": "$l"}}],
            }
        })
        root = self.make_repo(curr)
        base_path = root / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")
        code, lines, err = self.run_script(root, "--base-schema", str(base_path))
        self.assertEqual((code, err), (1, ""), lines)
        self.assertIn("missing_criteria open_box", lines)
        self.assertIn("missing_refusal_test open_box", lines)

    def test_unchanged_action_is_skipped_under_base_ref(self):
        schema = make_schema({
            "legacy_box": {
                "rules": [{"modify_object": "box", "set": {"label": "$l"}}],
            }
        })
        root = self.make_repo(schema)
        subprocess.run(["git", "-C", str(root), "init", "-q"], check=True, env=GIT_ENV)
        subprocess.run(["git", "-C", str(root), "add", "."], check=True, env=GIT_ENV)
        subprocess.run(
            ["git", "-C", str(root), "-c", "user.name=t", "-c", "user.email=t@x", "commit", "-q", "-m", "init"],
            check=True,
            env=GIT_ENV,
        )
        code, lines, err = self.run_script(root, "--base-ref", "HEAD")
        self.assertEqual((code, err), (0, ""), lines)
        self.assertEqual(lines[-1], "schema-criteria: 0 checked, 0 waived, 0 errors")

    def test_allowlist_waives_action(self):
        base = make_schema({})
        curr = make_schema({
            "waived_action": {"rules": [{"create_object": "box", "set": {}}]},
        })
        root = self.make_repo(
            curr,
            allowlist={"waivers": [{"action": "waived_action", "reason": "bootstrap", "owner": "lead"}]},
        )
        base_path = root / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")
        code, lines, err = self.run_script(root, "--base-schema", str(base_path), "--allowlist", str(root / "allow.json"))
        self.assertEqual((code, err), (0, ""), lines)
        self.assertIn("waived waived_action", lines)

    def test_rehearsal_refused_call_counts_as_negative_test(self):
        base = make_schema({})
        curr = make_schema({
            "seal_box": {
                "rules": [{"modify_object": "box", "set": {"label": "sealed"}}],
                "submission_criteria": [{"code": "already_sealed", "all": []}],
            }
        })
        rehearsal = (
            'refused(["action", "apply"], "submission_criteria", failed="other",\n'
            '    body={"action": "seal_box"})\n'
        )
        root = self.make_repo(curr, rehearsal_text=rehearsal)
        base_path = root / "base.json"
        base_path.write_text(json.dumps(base), encoding="utf-8")
        code, lines, err = self.run_script(root, "--base-schema", str(base_path))
        self.assertEqual((code, err), (0, ""), lines)

    def test_report_only_exits_zero_even_with_missing_criteria(self):
        curr = make_schema({
            "audit_me": {"rules": [{"create_object": "box", "set": {}}]},
        })
        root = self.make_repo(curr)
        code, lines, err = self.run_script(root, "--report-only")
        self.assertEqual((code, err), (0, ""), lines)
        self.assertIn("missing_criteria audit_me", lines)
        self.assertIn("(report-only)", lines[-1])


if __name__ == "__main__":
    unittest.main()
