# spec: specs/ap/ci.md#R16
import hashlib
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-ontology-pr.py")
SCHEMA = b'{"domain": "work", "version": 2}\n'
HEADER = "| what | name | result | base | candidate |"


def last(digest=hashlib.sha256(SCHEMA).hexdigest(), errors=0):
    return "ontology-try: complete; candidate work@2 sha256 %s; plan changes 1; differences 3; errors %d" % (digest, errors)


class CheckOntologyPrTest(unittest.TestCase):
    def check(self, *lines, schema=SCHEMA):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "work.schema.json"
            if schema is not None:
                path.write_bytes(schema)
            done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--schema", str(path)],
                                  capture_output=True, text=True, env=dict(os.environ, PR_BODY="\n".join(lines)))
        return done.returncode, done.stdout

    def test_the_table_of_this_schema_passes_with_its_differences(self):
        self.assertEqual(self.check("Adds a property.", HEADER, "| plan | /x | added | 0 heads |  |", last()), (0, "ontology-pr: ok\n"))
        self.assertEqual(self.check(HEADER + "\r", last() + "\r")[0], 0)
        self.assertEqual(self.check(HEADER, last("0" * 64), HEADER, last())[0], 0)  # an older table may stay in the body

    def test_a_body_without_the_table_fails(self):
        for body in ([], ["construct: action_type", "reuse_check: none"], [last()]):
            code, out = self.check(*body)
            self.assertEqual(code, 1)
            self.assertIn("table_missing", out)
            self.assertIn("run ontology/try", out)

    def test_a_trial_that_did_not_end_fails(self):
        for body in ([HEADER], [HEADER, last()[:-1]], [HEADER, "see " + last()]):
            code, out = self.check(*body)
            self.assertEqual((code, "trial_incomplete" in out), (1, True), out)

    def test_the_table_of_another_schema_fails(self):
        code, out = self.check(HEADER, last(), schema=SCHEMA + b" ")
        self.assertEqual((code, "another_schema" in out), (1, True), out)

    def test_errors_of_the_candidate_fail(self):
        code, out = self.check(HEADER, last(errors=2))
        self.assertEqual((code, "candidate_errors: 2" in out), (1, True), out)

    def test_an_unreadable_schema_is_a_usage_error(self):
        self.assertEqual(self.check(HEADER, last(), schema=None)[0], 2)


if __name__ == "__main__":
    unittest.main()
