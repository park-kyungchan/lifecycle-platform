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
SEPARATOR = "| --- | --- | --- | --- | --- |"
ROW = "| plan | /x | added | 0 heads |  |"
OLD = "0" * 64


def last(digest=hashlib.sha256(SCHEMA).hexdigest(), errors=0, rows=1, state="complete"):
    return "ontology-try: %s; candidate work@2 sha256 %s; rows %d; plan changes 1; differences 3; errors %d" % (state, digest, rows, errors)


def table(*args, rows=1, **values):
    return [HEADER, SEPARATOR, *[ROW] * rows, "", last(*args, rows=rows, **values)]


class CheckOntologyPrTest(unittest.TestCase):
    def check(self, *lines, schema=SCHEMA):
        with tempfile.TemporaryDirectory() as root:
            path = Path(root) / "work.schema.json"
            if schema is not None:
                path.write_bytes(schema)
            done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--schema", str(path)],
                                  capture_output=True, text=True, env=dict(os.environ, PR_BODY="\n".join(lines)))
        return done.returncode, done.stdout

    def refuses(self, code, *lines, **options):
        status, out = self.check(*lines, **options)
        self.assertEqual(status, 1, out)
        self.assertIn("ontology-pr: %s: " % code, out)
        self.assertIn("run ontology/try", out)

    def test_the_table_of_this_schema_passes_with_its_differences(self):
        self.assertEqual(self.check("Adds a property.", "", *table(rows=3), "", "More text."), (0, "ontology-pr: ok\n"))
        self.assertEqual(self.check(*[line + "\r" for line in table()])[0], 0)
        self.assertEqual(self.check(HEADER, SEPARATOR, ROW, last())[0], 0)
        self.assertEqual(self.check(*table(OLD), "", *table())[0], 0)  # an older table may stay in the body

    def test_a_body_without_the_table_fails(self):
        for body in ([], ["construct: action_type", "reuse_check: none"], [last()]):
            self.refuses("table_missing", *body)

    def test_the_last_line_counts_only_directly_after_its_own_table(self):
        for body in ([*table(OLD), last()],  # an older table with the new last line
                     [*table(), last()],
                     [last(), HEADER, SEPARATOR, ROW],
                     [HEADER, SEPARATOR, ROW, "", "Some text.", "", last()],
                     [HEADER, SEPARATOR, ROW, "", ROW, "", last()]):
            self.refuses("table_missing", *body)

    def test_a_table_without_its_head_or_a_row_fails(self):
        for body in ([HEADER, last()], [HEADER, SEPARATOR, last(rows=0)], [HEADER, SEPARATOR, "", last(rows=0)], [HEADER, ROW, last()],
                     [HEADER, "", SEPARATOR, ROW, last()], [SEPARATOR, ROW, last()], [HEADER, SEPARATOR, "| one cell |", last()]):
            self.refuses("table_missing", *body)

    def test_a_table_that_lost_rows_fails(self):
        self.refuses("table_cut", HEADER, SEPARATOR, ROW, "", last(rows=2))

    def test_a_trial_that_did_not_end_fails(self):
        for body in ([HEADER, SEPARATOR, ROW], [*table()[:-1], last()[:-1]], [*table()[:-1], "see " + last()], table(state="incomplete"),
                     [*table(), *table(state="incomplete")]):
            self.refuses("trial_incomplete", *body)

    def test_the_table_of_another_schema_fails(self):
        self.refuses("another_schema", *table(), schema=SCHEMA + b" ")

    def test_errors_of_the_candidate_fail(self):
        self.refuses("candidate_errors", *table(errors=2))
        self.refuses("candidate_errors", *table(), *table(errors=1))  # the last trial of this schema counts

    def test_an_unreadable_schema_is_a_usage_error(self):
        self.assertEqual(self.check(*table(), schema=None)[0], 2)


if __name__ == "__main__":
    unittest.main()
