#!/usr/bin/env python3
"""Run one deterministic modulo partition of a unittest file under ci/.

Usage: python3 -I -B ci/run_part.py <file> <k>/<n>
"""
import re
import sys
import unittest
from pathlib import Path

PART_RE = re.compile(r"([1-9][0-9]*)/([1-9][0-9]*)")


def iter_tests(suite):
    for item in suite:
        if isinstance(item, unittest.TestSuite):
            yield from iter_tests(item)
        else:
            yield item


def main(argv):
    if len(argv) != 3:
        print("usage: ci/run_part.py <file> <k>/<n>", file=sys.stderr)
        return 2
    filename, part_spec = argv[1], argv[2]
    if not filename or "/" in filename or "\\" in filename or filename in (".", ".."):
        print(f"run_part_invalid_file@ci/run_part.py: {filename}", file=sys.stderr)
        return 2
    if not (Path("ci") / filename).is_file():
        print(f"run_part_missing@ci/run_part.py: ci/{filename}", file=sys.stderr)
        return 2
    match = PART_RE.fullmatch(part_spec)
    if not match:
        print(f"run_part_invalid_part@ci/run_part.py: {part_spec}", file=sys.stderr)
        return 2
    k, n = int(match.group(1)), int(match.group(2))
    if k > n:
        print(f"run_part_invalid_part@ci/run_part.py: {part_spec} (k must be 1..n)", file=sys.stderr)
        return 2

    loader = unittest.TestLoader()
    suite = loader.discover("ci", pattern=filename)
    if loader.errors:
        for err in loader.errors:
            print(err, file=sys.stderr)
        print(f"run_part_load_failed@ci/run_part.py: ci/{filename}", file=sys.stderr)
        return 1

    all_tests = sorted(iter_tests(suite), key=lambda t: t.id())
    selected = [t for i, t in enumerate(all_tests) if i % n == k - 1]
    if not selected:
        print(f"run_part_empty@ci/run_part.py: {filename} {k}/{n} (0/{len(all_tests)} tests)", file=sys.stderr)
        return 1

    result = unittest.TextTestRunner().run(unittest.TestSuite(selected))
    print(f"run_part: {filename} {k}/{n} ({result.testsRun}/{len(all_tests)} tests)", file=sys.stderr)
    return 0 if result.wasSuccessful() else 1


if __name__ == "__main__":
    sys.exit(main(sys.argv))
