#!/usr/bin/env python3
"""Check that new or modified non-read actions declare submission_criteria and refusal tests.

Usage:
  python3 -I -B ci/check-schema-criteria.py [--base-ref <ref> | --base-schema <path> | --report-only]
      [--schema <path>] [--allowlist <path>] [--tests-dir <path>] [--rehearsal <path>] [<repository root>]

For each checked non-read action (an action in `action_types` whose `rules` is a non-empty list):
  1. It must declare at least one entry in `submission_criteria` (with a non-empty string `code`),
     unless explicitly waived in the allowlist JSON (`{"waivers": [{"action": "...", "reason": "...", "owner": "..."}]}`).
  2. It must have a negative refusal test reference in `crates/ap/tests/` or `ontology/rehearsal.sh`:
     either an exact whole-word match for one of its `submission_criteria[*].code` values, or a
     refusal assertion referencing the action name.

With `--base-ref <ref>`, only actions added or modified relative to `<ref>:<schema>` are checked.
With `--base-schema <path>`, only actions added or modified relative to `<path>` are checked.
With `--report-only`, all non-read actions are audited and reported with exit code 0.
"""
import argparse
import json
import os
import re
import subprocess
import sys

DEFAULT_SCHEMA = "ontology/work.schema.json"
DEFAULT_TESTS_DIR = "crates/ap/tests"
DEFAULT_REHEARSAL = "ontology/rehearsal.sh"
REFUSAL_HINT = re.compile(r"refus|submission_criteria|Err\(|exit\s*==\s*2", re.IGNORECASE)


class Unreadable(Exception):
    pass


def load_json(path, label):
    try:
        with open(path, encoding="utf-8") as handle:
            data = json.load(handle)
    except (OSError, ValueError) as exc:
        raise Unreadable("cannot read %s: %s" % (label, type(exc).__name__))
    if not isinstance(data, dict):
        raise Unreadable("%s is not a JSON object" % label)
    return data


def load_git_json(root, ref, rel_path):
    if ref.startswith("-"):
        raise Unreadable("invalid base ref %r" % ref)
    try:
        done = subprocess.run(
            ["git", "-C", root, "show", "%s:%s" % (ref, rel_path)],
            capture_output=True,
            text=True,
        )
    except OSError as exc:
        raise Unreadable("cannot run git show for %s:%s: %s" % (ref, rel_path, type(exc).__name__))
    if done.returncode != 0:
        raise Unreadable("cannot read %s:%s" % (ref, rel_path))
    try:
        data = json.loads(done.stdout)
    except ValueError as exc:
        raise Unreadable("%s:%s is not valid JSON: %s" % (ref, rel_path, type(exc).__name__))
    if not isinstance(data, dict):
        raise Unreadable("%s:%s is not a JSON object" % (ref, rel_path))
    return data


def load_allowlist(path):
    if path is None:
        return set()
    data = load_json(path, path)
    waivers = data.get("waivers", [])
    if not isinstance(waivers, list):
        raise Unreadable("allowlist waivers is not a list")
    out = set()
    for item in waivers:
        if not isinstance(item, dict):
            raise Unreadable("allowlist waiver must be an object")
        for field in ("action", "reason", "owner"):
            val = item.get(field)
            if not isinstance(val, str) or not val.strip():
                raise Unreadable("allowlist waiver must have non-empty string %s" % field)
        out.add(item["action"].strip())
    return out


def non_read_actions(schema):
    actions = schema.get("action_types")
    if actions is None:
        return {}
    if not isinstance(actions, dict):
        raise Unreadable("action_types is not a JSON object")
    out = {}
    for name, decl in actions.items():
        if not isinstance(decl, dict):
            raise Unreadable("action type %s is not a JSON object" % name)
        rules = decl.get("rules")
        if isinstance(rules, list) and len(rules) > 0:
            out[name] = decl
    return out


def criteria_codes(decl):
    criteria = decl.get("submission_criteria")
    if not isinstance(criteria, list) or not criteria:
        return None
    codes = []
    for entry in criteria:
        if isinstance(entry, dict):
            code = entry.get("code")
            if isinstance(code, str) and code.strip():
                codes.append(code.strip())
    return codes if codes else None


TOKEN_RE = re.compile(r"[A-Za-z0-9_]+")


def to_pascal(name):
    return "".join(part[:1].upper() + part[1:] for part in name.split("_") if part)


def tokenize(text):
    return frozenset(TOKEN_RE.findall(text))


def read_test_corpus(tests_dir, rehearsal):
    rust_files = []
    if tests_dir and os.path.isdir(tests_dir):
        for dirpath, dirnames, filenames in os.walk(tests_dir):
            dirnames.sort()
            for fname in sorted(filenames):
                if fname.endswith(".rs"):
                    fpath = os.path.join(dirpath, fname)
                    try:
                        with open(fpath, encoding="utf-8", errors="replace") as handle:
                            text = handle.read()
                            rust_files.append((fpath, text, tokenize(text)))
                    except OSError:
                        pass
    rehearsal_text = ""
    rehearsal_tokens = frozenset()
    if rehearsal and os.path.isfile(rehearsal):
        try:
            with open(rehearsal, encoding="utf-8", errors="replace") as handle:
                rehearsal_text = handle.read()
                rehearsal_tokens = tokenize(rehearsal_text)
        except OSError:
            pass
    return rust_files, rehearsal_text, rehearsal_tokens


def has_refusal_test(action_name, codes, rust_files, rehearsal_text, rehearsal_tokens):
    pascal = to_pascal(action_name)
    all_entries = [(text, tokens) for _, text, tokens in rust_files]
    if rehearsal_text:
        all_entries.append((rehearsal_text, rehearsal_tokens))

    # A criterion code match must appear in the same file as the action name (or its PascalCase type name).
    for code in codes or []:
        for _, tokens in all_entries:
            if code in tokens and (action_name in tokens or pascal in tokens):
                return True

    # Check rehearsal.sh for `refused(...)` blocks mentioning the action within a short window.
    if rehearsal_text and action_name in rehearsal_tokens:
        r_lines = rehearsal_text.splitlines()
        for idx, line in enumerate(r_lines):
            if "refused(" in line:
                window = "\n".join(r_lines[idx : idx + 6])
                w_tokens = tokenize(window)
                if action_name in w_tokens or pascal in w_tokens:
                    return True

    # Check Rust integration tests for a refusal hint near the action name.
    for _, text, tokens in rust_files:
        if action_name not in tokens and pascal not in tokens:
            continue
        lines = text.splitlines()
        for idx, line in enumerate(lines):
            l_tokens = tokenize(line)
            if action_name in l_tokens or pascal in l_tokens:
                start = max(0, idx - 5)
                end = min(len(lines), idx + 6)
                window = "\n".join(lines[start:end])
                if REFUSAL_HINT.search(window):
                    return True
    return False


def resolve_path(root, value):
    return value if os.path.isabs(value) else os.path.join(root, value)


def run(root, schema_rel=DEFAULT_SCHEMA, base_ref=None, base_schema=None, report_only=False,
        allowlist=None, tests_dir=DEFAULT_TESTS_DIR, rehearsal=DEFAULT_REHEARSAL):
    schema_path = resolve_path(root, schema_rel)
    current = load_json(schema_path, schema_rel)
    curr_actions = non_read_actions(current)

    if base_ref is not None:
        base_rel = schema_rel
        if os.path.isabs(base_rel):
            base_rel = os.path.relpath(base_rel, root)
        base = load_git_json(root, base_ref, base_rel)
        base_actions = non_read_actions(base)
        checked = [n for n, d in curr_actions.items() if n not in base_actions or base_actions[n] != d]
    elif base_schema is not None:
        base = load_json(resolve_path(root, base_schema), base_schema)
        base_actions = non_read_actions(base)
        checked = [n for n, d in curr_actions.items() if n not in base_actions or base_actions[n] != d]
    else:
        checked = list(curr_actions.keys())

    waived_set = load_allowlist(resolve_path(root, allowlist) if allowlist else None)
    rust_files, rehearsal_text, rehearsal_tokens = read_test_corpus(
        resolve_path(root, tests_dir) if tests_dir else None,
        resolve_path(root, rehearsal) if rehearsal else None,
    )

    lines = []
    waived = 0
    errors = 0
    for name in checked:
        if name in waived_set:
            waived += 1
            lines.append("waived %s" % name)
            continue
        codes = criteria_codes(curr_actions[name])
        if codes is None:
            errors += 1
            lines.append("missing_criteria %s" % name)
        if not has_refusal_test(name, codes, rust_files, rehearsal_text, rehearsal_tokens):
            errors += 1
            lines.append("missing_refusal_test %s" % name)

    mode = " (report-only)" if report_only else ""
    lines.append(
        "schema-criteria%s: %d checked, %d waived, %d errors"
        % (mode, len(checked), waived, errors)
    )
    if report_only:
        return lines, 0
    return lines, 1 if errors else 0


def build_parser():
    parser = argparse.ArgumentParser(description="Check schema action submission_criteria and refusal tests.")
    scope = parser.add_mutually_exclusive_group()
    scope.add_argument("--base-ref", help="Git ref to diff action_types against.")
    scope.add_argument("--base-schema", help="Path to base schema JSON to diff action_types against.")
    scope.add_argument("--report-only", action="store_true", help="Audit all actions and exit 0.")
    parser.add_argument("--schema", default=DEFAULT_SCHEMA, help="Path to schema JSON.")
    parser.add_argument("--allowlist", help="Optional allowlist JSON file with waivers.")
    parser.add_argument("--tests-dir", default=DEFAULT_TESTS_DIR, help="Path to Rust tests directory.")
    parser.add_argument("--rehearsal", default=DEFAULT_REHEARSAL, help="Path to rehearsal script.")
    parser.add_argument("root", nargs="?", default=".", help="Repository root.")
    return parser


def main(argv):
    parser = build_parser()
    try:
        args = parser.parse_args(argv[1:])
    except SystemExit as exc:
        return 2 if exc.code != 0 else 0
    try:
        lines, code = run(
            args.root,
            schema_rel=args.schema,
            base_ref=args.base_ref,
            base_schema=args.base_schema,
            report_only=args.report_only,
            allowlist=args.allowlist,
            tests_dir=args.tests_dir,
            rehearsal=args.rehearsal,
        )
    except Unreadable as exc:
        print("schema-criteria: %s" % exc, file=sys.stderr)
        return 2
    print("\n".join(lines))
    return code


if __name__ == "__main__":
    sys.exit(main(sys.argv))
