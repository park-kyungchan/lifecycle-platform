#!/usr/bin/env python3
"""Check that schema-touching PR bodies include the structured ontology design block.

Required keys (each with a non-empty, non-placeholder value):
  - construct
  - decision_table_row
  - anti_patterns_checked
  - reuse_check

Usage:
  python3 -I -B ci/check-ontology-pr.py [--pr-body-file <path|->] [--pr-body-env <VAR>] [--skip-if-env-empty]
  python3 -I -B ci/check-ontology-pr.py --self-test
"""
import argparse
import json
import os
import re
import sys

REQUIRED_KEYS = ("construct", "decision_table_row", "anti_patterns_checked", "reuse_check")
PLACEHOLDERS = frozenset(("todo", "tbd", "xxx", "???"))
LINE_RE = re.compile(
    r"^\s*(?:[-*+]\s+)?\*{0,2}`?("
    + "|".join(re.escape(k) for k in REQUIRED_KEYS)
    + r")`?\*{0,2}\s*[:=]\*{0,2}\s*(.*?)\s*$"
)
JSON_BLOCK_RE = re.compile(r"```json\s*(\{.*?\})\s*```", re.DOTALL | re.IGNORECASE)


def clean_value(raw):
    val = str(raw).strip()
    if val.startswith("`") and val.endswith("`") and len(val) >= 2:
        val = val[1:-1].strip()
    if val.startswith('"') and val.endswith('"') and len(val) >= 2:
        val = val[1:-1].strip()
    if not val:
        return None
    if val.lower() in PLACEHOLDERS:
        return None
    return val


def extract_fields(text):
    found = {}

    stripped = text.strip()
    if stripped.startswith("{"):
        try:
            obj = json.loads(stripped)
            if isinstance(obj, dict):
                for key in REQUIRED_KEYS:
                    if key in obj and isinstance(obj[key], (str, list)):
                        val = ", ".join(str(x).strip() for x in obj[key] if str(x).strip()) if isinstance(obj[key], list) else obj[key]
                        cleaned = clean_value(val)
                        if cleaned is not None:
                            found[key] = cleaned
        except ValueError:
            pass

    for match in JSON_BLOCK_RE.finditer(text):
        try:
            obj = json.loads(match.group(1))
        except ValueError:
            continue
        if isinstance(obj, dict):
            for key in REQUIRED_KEYS:
                if key in obj and key not in found and isinstance(obj[key], (str, list)):
                    val = ", ".join(str(x).strip() for x in obj[key] if str(x).strip()) if isinstance(obj[key], list) else obj[key]
                    cleaned = clean_value(val)
                    if cleaned is not None:
                        found[key] = cleaned

    for line in text.splitlines():
        m = LINE_RE.match(line)
        if not m:
            continue
        key, raw_val = m.group(1), m.group(2)
        if key not in found:
            cleaned = clean_value(raw_val)
            if cleaned is not None:
                found[key] = cleaned

    return found


def check_text(text):
    found = extract_fields(text)
    missing = [k for k in REQUIRED_KEYS if k not in found]
    lines = []
    for k in missing:
        lines.append("missing %s" % k)
    if missing:
        lines.append("ontology-pr: missing %d of %d required fields" % (len(missing), len(REQUIRED_KEYS)))
        return lines, 1
    lines.append("ontology-pr: ok (%d/%d fields present)" % (len(found), len(REQUIRED_KEYS)))
    return lines, 0


def self_test():
    good_md = """## Ontology
- **construct**: action_type
- decision_table_row: mutating state transition with invariant
- anti_patterns_checked: no_description, string_key, single_property_action, vague_name
- reuse_check: extended existing review object, no duplicate type
"""
    lines, code = check_text(good_md)
    assert code == 0, lines

    good_json = '```json\n{"construct":"object_type","decision_table_row":"row 2","anti_patterns_checked":["vague_name"],"reuse_check":"checked"}\n```'
    lines, code = check_text(good_json)
    assert code == 0, lines

    bad_missing = "construct: action_type\ndecision_table_row: row 1\n"
    lines, code = check_text(bad_missing)
    assert code == 1 and "missing anti_patterns_checked" in lines and "missing reuse_check" in lines, lines

    bad_placeholder = (
        "construct: action_type\n"
        "decision_table_row: TBD\n"
        "anti_patterns_checked: checked\n"
        "reuse_check: \n"
    )
    lines, code = check_text(bad_placeholder)
    assert code == 1 and "missing decision_table_row" in lines and "missing reuse_check" in lines, lines
    print("ontology-pr self-test: ok")
    return 0


def main(argv):
    parser = argparse.ArgumentParser(description="Check structured ontology design block in PR body.")
    source = parser.add_mutually_exclusive_group()
    source.add_argument("--pr-body-file", help="Path to PR body file, or '-' for stdin.")
    source.add_argument("--pr-body-env", help="Environment variable holding the PR body.")
    parser.add_argument("--skip-if-env-empty", action="store_true", help="Exit 0 when --pr-body-env is unset or empty.")
    parser.add_argument("--self-test", action="store_true", help="Run built-in self-test.")
    try:
        args = parser.parse_args(argv[1:])
    except SystemExit as exc:
        return 2 if exc.code != 0 else 0

    if args.self_test:
        return self_test()

    if args.pr_body_env:
        text = os.environ.get(args.pr_body_env, "")
        if not text.strip():
            if args.skip_if_env_empty:
                print("ontology-pr: skipped (empty %s)" % args.pr_body_env)
                return 0
            print("ontology-pr: empty %s" % args.pr_body_env, file=sys.stderr)
            return 1
    elif args.pr_body_file and args.pr_body_file != "-":
        try:
            with open(args.pr_body_file, encoding="utf-8") as handle:
                text = handle.read()
        except OSError as exc:
            print("ontology-pr: cannot read %s: %s" % (args.pr_body_file, type(exc).__name__), file=sys.stderr)
            return 2
    else:
        text = sys.stdin.read()

    lines, code = check_text(text)
    print("\n".join(lines))
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv))
