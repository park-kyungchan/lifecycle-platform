#!/usr/bin/env python3
"""Check that a pull request that changes ontology/work.schema.json carries the table of ontology/try for that file.

Usage: python3 -I -B ci/check-ontology-pr.py --pr-body-env <VAR> [--schema <path>]

ontology/try tries the candidate on a copy of the live data and prints a Markdown table of base against candidate. Its
last line stands directly after the table; it names the SHA-256 of the file it tried and counts the rows. The check
passes when the last such line in <VAR> that names the schema file of this commit follows its own whole table and says
that the trial was complete and without errors. The differences are for the reviewer to read. Exit 0: it holds. 1: it
does not, and the reason is a line. 2: usage or an unreadable file.
"""
import argparse
import hashlib
import os
import re
import sys

HEADER = "| what | name | result | base | candidate |"
SEPARATOR = "| --- | --- | --- | --- | --- |"
LAST = (r"ontology-try: (?P<state>complete|incomplete); candidate work@\d+ sha256 (?P<sha256>[0-9a-f]{64}); rows (?P<rows>\d+); "
        r"plan changes \d+; differences \d+; errors (?P<errors>\d+)")
# The last line of a trial, with the table when one stands directly before it: only blank lines may lie between them.
TRIAL = re.compile(r"^(?:%s\n%s\n(?P<table>(?:\|(?:[^|\n]*\|){5}\n)+)\n*)?%s$" % (re.escape(HEADER), re.escape(SEPARATOR), LAST), re.MULTILINE)


def problems(body, digest):
    text = "\n".join(line.strip() for line in body.splitlines())
    trials = list(TRIAL.finditer(text))
    if not trials:
        if HEADER in text.split("\n"):
            return ["trial_incomplete: the body does not hold the last line of ontology/try"]
        return ["table_missing: the body holds no table of ontology/try"]
    tried = [trial for trial in trials if trial["sha256"] == digest]
    if not tried:
        return ["another_schema: the table is of sha256 %s, the schema of this commit is %s" % (trials[-1]["sha256"], digest)]
    trial = tried[-1]
    if not trial["table"]:
        return ["table_missing: no table of ontology/try stands directly before the last line that names this schema"]
    if trial["table"].count("\n") != int(trial["rows"]):
        return ["table_cut: the table holds %d rows, its last line counts %s" % (trial["table"].count("\n"), trial["rows"])]
    if trial["state"] != "complete":
        return ["trial_incomplete: the time limit left submissions out; a higher --limit gives them time"]
    if trial["errors"] != "0":
        return ["candidate_errors: %s rows are errors, on the candidate alone or on both sides" % trial["errors"]]
    return []


def main(argv):
    parser = argparse.ArgumentParser(description="Check the table of ontology/try in a pull request body.")
    parser.add_argument("--pr-body-env", required=True, help="environment variable that holds the body")
    parser.add_argument("--schema", default="ontology/work.schema.json")
    args = parser.parse_args(argv)
    try:
        with open(args.schema, "rb") as handle:
            digest = hashlib.sha256(handle.read()).hexdigest()
    except OSError as error:
        print("ontology-pr: cannot read %s: %s" % (args.schema, type(error).__name__), file=sys.stderr)
        return 2
    found = problems(os.environ.get(args.pr_body_env, ""), digest)
    for problem in found:
        print("ontology-pr: " + problem)
    print("ontology-pr: run ontology/try %s on the host and put its whole output in the pull request body" % args.schema
          if found else "ontology-pr: ok")
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
