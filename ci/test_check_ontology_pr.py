import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-ontology-pr.py")


class CheckOntologyPrTest(unittest.TestCase):
    def run_script(self, *args, input_text=None, env=None):
        run_env = dict(os.environ)
        if env:
            run_env.update(env)
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *args],
            input=input_text,
            capture_output=True,
            text=True,
            env=run_env,
        )
        return done.returncode, done.stdout.splitlines(), done.stderr

    def test_self_test_passes(self):
        code, lines, err = self.run_script("--self-test")
        self.assertEqual((code, err), (0, ""), lines)
        self.assertIn("ontology-pr self-test: ok", lines)

    def test_markdown_block_passes(self):
        body = (
            "## Summary\n"
            "- **construct:** action_type\n"
            "- decision_table_row: state transition with submission_criteria\n"
            "- anti_patterns_checked: no_description, string_key, unreferenced_type, single_property_action, vague_name\n"
            "- reuse_check: checked existing actions, none match\n"
        )
        code, lines, err = self.run_script(input_text=body)
        self.assertEqual((code, err), (0, ""), lines)
        self.assertEqual(lines[-1], "ontology-pr: ok (4/4 fields present)")

    def test_json_code_fence_passes(self):
        body = (
            "PR body\n```json\n"
            '{"construct":"link_type","decision_table_row":"m:n relation",'
            '"anti_patterns_checked":["vague_name"],"reuse_check":"none"}\n'
            "```\n"
        )
        with tempfile.TemporaryDirectory() as td:
            p = Path(td) / "body.md"
            p.write_text(body, encoding="utf-8")
            code, lines, err = self.run_script("--pr-body-file", str(p))
        self.assertEqual((code, err), (0, ""), lines)

    def test_missing_and_placeholder_fields_fail(self):
        body = (
            "construct: action_type\n"
            "decision_table_row: TBD\n"
            "anti_patterns_checked: checked\n"
        )
        code, lines, err = self.run_script(input_text=body)
        self.assertEqual((code, err), (1, ""), lines)
        self.assertIn("missing decision_table_row", lines)
        self.assertIn("missing reuse_check", lines)

    def test_env_skip_when_empty(self):
        code, lines, err = self.run_script("--pr-body-env", "TEST_EMPTY_PR_BODY", "--skip-if-env-empty",
                                           env={"TEST_EMPTY_PR_BODY": ""})
        self.assertEqual((code, err), (0, ""), lines)
        self.assertTrue(lines[0].startswith("ontology-pr: skipped"))

    def test_unreadable_file_exits_two(self):
        code, _, err = self.run_script("--pr-body-file", "/nonexistent/pr-body.md")
        self.assertEqual(code, 2, err)


if __name__ == "__main__":
    unittest.main()
