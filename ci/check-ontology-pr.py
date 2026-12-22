#!/usr/bin/env python3
"""Check that a pull request that changes ontology/work.schema.json carries the table of ontology/try for that file.

Usage: python3 -I -B ci/check-ontology-pr.py --pr-body-env <VAR> [--schema <path>]

ontology/try tries the candidate on a copy of the live data and prints a Markdown table of base against candidate. Its
last line names the SHA-256 of the file it tried. This check passes when the body in <VAR> holds the head of the
table and that line, the line names the schema file of this commit, and it reports no error. The differences are for
the reviewer to read. Exit 0: it holds. 1: it does not, and each reason is a line. 2: usage or an unreadable file.
"""
import argparse
import hashlib
import os
import re
import sys

HEADER = "| what | name | result | base | candidate |"
LAST = re.compile(r"ontology-try: complete; candidate work@\d+ sha256 ([0-9a-f]{64}); plan changes \d+; differences \d+; errors (\d+)")


def problems(body, digest):
    lines = [line.strip() for line in body.splitlines()]
    if HEADER not in lines:
        return ["table_missing: the body holds no table of ontology/try"]
    ends = [match for match in map(LAST.fullmatch, lines) if match]
    if not ends:
        return ["trial_incomplete: the body does not hold the last line of ontology/try"]
    tried = [match for match in ends if match[1] == digest]
    if not tried:
        return ["another_schema: the table is of sha256 %s, the schema of this commit is %s" % (ends[-1][1], digest)]
    if tried[-1][2] != "0":
        return ["candidate_errors: %s calls fail on the candidate that the base answers" % tried[-1][2]]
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
