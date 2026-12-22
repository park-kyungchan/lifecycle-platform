#!/usr/bin/env python3
"""Check a pull request that changes ontology/work.schema.json.
Usage: python3 -I -B ci/check-ontology-pr.py --pr-body-env <VAR> [--schema <path>]
    [--base-ref <ref> | --base-schema <path>] [--corpus <dir>]
With a base schema (--base-ref, --base-schema, or BASE_SHA), prints the non-blocking change
class and refuses (exit 1) added or non-description-changed constructs lacking a valid
palantir/docs/ line range (checked on disk when --corpus exists). Exit: 0 ok, 1 refused, 2 usage."""
import argparse, collections, hashlib, json, os, re, subprocess, sys
from pathlib import Path

HEADER = "| what | name | result | base | candidate |"
SEPARATOR = "| --- | --- | --- | --- | --- |"
LAST = (r"ontology-try: (?P<state>complete|incomplete); candidate work@\d+ sha256 (?P<sha256>[0-9a-f]{64}); rows (?P<rows>\d+); "
        r"plan changes \d+; differences \d+; errors (?P<errors>\d+)")
# The last line of a trial, with the table when one stands directly before it: only blank lines may lie between them.
TRIAL = re.compile(r"^(?:%s\n%s\n(?P<table>(?:\|(?:[^|\n]*\|){5}\n)+)\n*)?%s$" % (re.escape(HEADER), re.escape(SEPARATOR), LAST), re.MULTILINE)
DEFAULT_CORPUS = "/root/workspace/external/reference-docs"
AUTHORITY_TERMS = ("owner_word", "hold", "confirm", "waive", "install", "prune")
CITE_SECTIONS = (("object_types", "object"), ("link_types", "link"), ("action_types", "action"), ("functions", "function"), ("interfaces", "interface"))
CLASS_SECTIONS = CITE_SECTIONS + (("value_types", "value_type"),)
FENCE_OPEN_RE = re.compile(r"^[ \t]*(`{3,}|~{3,})")
DOCS_REF_RE = re.compile(r"(?<![A-Za-z0-9_./-])(?:/root/workspace/external/reference-docs/)?(?P<fpath>palantir/docs/[A-Za-z0-9_./-]+\.md)(?::(?P<range>[0-9A-Za-z_-]*))?(?![A-Za-z0-9_:-])")
RANGE_RE = re.compile(r"^(?P<a>[0-9]+)(?:-(?P<b>[0-9]+))?$")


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


def parse_schema(raw, label):
    try:
        data = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error:
        raise ValueError("cannot parse %s: %s" % (label, type(error).__name__))
    if not isinstance(data, dict):
        raise ValueError("%s is not a JSON object" % label)
    return data


def load_git_schema(schema_path, ref):
    if ref.startswith("-"): raise ValueError("invalid base ref %r" % ref)
    resolved = Path(schema_path).resolve()
    top = subprocess.run(["git", "-C", str(resolved.parent if resolved.parent.is_dir() else Path.cwd()), "rev-parse", "--show-toplevel"], capture_output=True, text=True)
    if top.returncode != 0: raise ValueError("cannot locate git repository for %s" % schema_path)
    root = Path(top.stdout.strip()).resolve()
    rel = resolved.relative_to(root).as_posix()
    if subprocess.run(["git", "-C", str(root), "rev-parse", "--verify", "%s^{commit}" % ref], capture_output=True).returncode != 0: raise ValueError("cannot resolve base ref %s" % ref)
    if subprocess.run(["git", "-C", str(root), "cat-file", "-e", "%s:%s" % (ref, rel)], capture_output=True).returncode != 0: return {}
    shown = subprocess.run(["git", "-C", str(root), "show", "%s:%s" % (ref, rel)], capture_output=True)
    if shown.returncode != 0: raise ValueError("cannot read %s:%s" % (ref, rel))
    return parse_schema(shown.stdout, "%s:%s" % (ref, rel))


def strip_prose(value, keys=("description",)):
    if isinstance(value, dict):
        return {k: strip_prose(v, keys) for k, v in value.items() if not (k in keys and isinstance(v, str))}
    return [strip_prose(x, keys) for x in value] if isinstance(value, list) else value


def has_authority(value):
    if isinstance(value, dict):
        return "restricted" in value or any(any(t in k for t in AUTHORITY_TERMS) or has_authority(v) for k, v in value.items())
    return any(has_authority(x) for x in value) if isinstance(value, list) else any(t in json.dumps(value) for t in AUTHORITY_TERMS)


def diff_authority(old, new):
    if old == new:
        return False
    if isinstance(old, dict) and isinstance(new, dict):
        return any(((k in old) != (k in new) or old.get(k) != new.get(k))
                   and (k == "restricted" or any(t in k for t in AUTHORITY_TERMS) or diff_authority(old.get(k), new.get(k)))
                   for k in old.keys() | new.keys())
    if isinstance(old, list) and isinstance(new, list):
        c_old, c_new = (collections.Counter(json.dumps(x, sort_keys=True) for x in seq) for seq in (old, new))
        return any(has_authority(json.loads(s)) for s in (c_old - c_new) + (c_new - c_old))
    return has_authority(old) or has_authority(new)


def authority_refs(schemas):
    refs, seen = {"function": set(), "value_type": set()}, set()
    stack = [v for s in schemas for sec, _ in CLASS_SECTIONS if isinstance(s.get(sec), dict)
             for n, v in s[sec].items() if any(t in n for t in AUTHORITY_TERMS)]
    while stack or (todo := refs["function"] - seen):
        if not stack:
            seen |= todo
            stack = [s["functions"][n] for s in schemas if isinstance(s.get("functions"), dict) for n in todo & s["functions"].keys()]
            continue
        item = stack.pop()
        if isinstance(item, dict):
            for k, v in item.items():
                if k in ("fn", "value_type") and isinstance(v, str): refs["function" if k == "fn" else k].add(v)
                stack.append(v)
        elif isinstance(item, list): stack.extend(item)
    return refs


def change_class(base, head):
    reasons, refs = ["grants"] if base.get("grants") != head.get("grants") else [], authority_refs((base, head))
    for section, kind in CLASS_SECTIONS:
        bs, hs = base.get(section) or {}, head.get(section) or {}
        if not isinstance(bs, dict) or not isinstance(hs, dict):
            raise ValueError("%s is not a JSON object" % section)
        for name in sorted(bs.keys() | hs.keys()):
            old, new = (strip_prose(s.get(name), ("description", "message")) for s in (bs, hs))
            if old != new and (any(t in name for t in AUTHORITY_TERMS) or name in refs.get(kind, ()) or diff_authority(old, new)):
                reasons.append("%s:%s" % (kind, name))
    return ("authority", reasons) if reasons else ("ordinary", [])


def changed_constructs(base, head):
    out = []
    for section, _ in CITE_SECTIONS:
        bs, hs = base.get(section) or {}, head.get(section) or {}
        if not isinstance(bs, dict) or not isinstance(hs, dict):
            raise ValueError("%s is not a JSON object" % section)
        out.extend((section, name) for name in sorted(hs) if name not in bs or strip_prose(bs[name]) != strip_prose(hs[name]))
    return out


def validate_ref(match, corpus_dir, docs_root, cache):
    raw, fpath, span = match.group(0), match.group("fpath"), match.group("range")
    parsed = RANGE_RE.match(span) if span is not None and ".." not in fpath.split("/") else None
    if not parsed: return "citation_form", "%s is not a valid palantir/docs/ line range" % raw
    start, end = int(parsed.group("a")), int(parsed.group("b") or parsed.group("a"))
    if start < 1 or end < start: return "citation_range", "%s is not a valid line range" % raw
    if docs_root is None: return None
    target = (Path(corpus_dir) / fpath).resolve()
    try: inside = os.path.commonpath([str(docs_root), str(target)]) == str(docs_root)
    except ValueError: inside = False
    if not inside or not target.is_file(): return "citation_missing_file", "%s does not exist in %s" % (fpath, corpus_dir)
    if target not in cache:
        data = target.read_bytes()
        cache[target] = (data.count(b"\n") + (0 if data.endswith(b"\n") else 1)) if data else 0
    return ("citation_range", "%s exceeds %d lines" % (raw, cache[target])) if end > cache[target] else None


def citation_problems(body, constructs, corpus_dir):
    if not constructs:
        return []
    docs_path = Path(corpus_dir) / "palantir" / "docs"
    docs_root = docs_path.resolve() if docs_path.is_dir() else None
    patterns = {k: re.compile(r"(?<![A-Za-z0-9_.])(?:%s\.)?%s(?![A-Za-z0-9_])" % (re.escape(k[0]), re.escape(k[1]))) for k in constructs}
    refs_by_key = {k: [] for k in constructs}
    fence_char, fence_len = None, 0
    for line in body.splitlines():
        if fence_char is not None:
            stripped = line.lstrip(" \t")
            if stripped.startswith(fence_char * fence_len) and stripped.strip(fence_char + " \t") == "":
                fence_char, fence_len = None, 0
            continue
        fence = FENCE_OPEN_RE.match(line)
        if fence:
            fence_char, fence_len = fence.group(1)[0], len(fence.group(1))
            continue
        refs = list(DOCS_REF_RE.finditer(line))
        if not refs:
            continue
        # Remove matched citation spans before searching for construct names so path segments do not match them.
        masked = DOCS_REF_RE.sub(lambda m: " " * (m.end() - m.start()), line)
        for key, pattern in patterns.items():
            if pattern.search(masked):
                refs_by_key[key].extend(refs)
    found, cache = [], {}
    for key in constructs:
        label, refs = "%s.%s" % key, refs_by_key[key]
        if not refs:
            found.append("citation_missing: %s lacks a palantir/docs/ line range" % label)
            continue
        errs = [e for ref in refs if (e := validate_ref(ref, corpus_dir, docs_root, cache)) is not None]
        found.extend(dict.fromkeys("%s: %s: %s" % (code, label, text) for code, text in errs))
    return found


def main(argv):
    parser = argparse.ArgumentParser(description="Check a pull request that changes ontology/work.schema.json.")
    parser.add_argument("--pr-body-env", required=True, help="environment variable that holds the body")
    parser.add_argument("--schema", default="ontology/work.schema.json")
    group = parser.add_mutually_exclusive_group()
    group.add_argument("--base-ref", help="git ref holding the base schema")
    group.add_argument("--base-schema", help="path to the base schema JSON file")
    parser.add_argument("--corpus", default=DEFAULT_CORPUS, help="local corpus directory for existence checks")
    args = parser.parse_args(argv)
    try:
        raw = Path(args.schema).read_bytes()
    except OSError as error:
        print("ontology-pr: cannot read %s: %s" % (args.schema, type(error).__name__), file=sys.stderr)
        return 2
    base_ref = args.base_ref if args.base_ref is not None else (os.environ.get("BASE_SHA") or None)
    base_data = head_data = None
    try:
        if args.base_schema is not None:
            base_data = parse_schema(Path(args.base_schema).read_bytes(), args.base_schema)
            head_data = parse_schema(raw, args.schema)
        elif base_ref:
            base_data = load_git_schema(args.schema, base_ref)
            head_data = parse_schema(raw, args.schema)
    except (OSError, ValueError) as error:
        print("ontology-pr: %s" % error, file=sys.stderr)
        return 2
    body = os.environ.get(args.pr_body_env, "")
    table_found, cite_found = problems(body, hashlib.sha256(raw).hexdigest()), []
    if base_data is not None and head_data is not None:
        try:
            label, reasons = change_class(base_data, head_data)
            constructs = changed_constructs(base_data, head_data)
        except ValueError as error:
            print("ontology-pr: %s" % error, file=sys.stderr)
            return 2
        print("ontology-pr: class: %s" % ("authority (%s)" % ", ".join(reasons) if label == "authority" else "ordinary"))
        cite_found = citation_problems(body, constructs, args.corpus)
    for problem in table_found + cite_found:
        print("ontology-pr: " + problem)
    if table_found:
        print("ontology-pr: run ontology/try %s on the host and put its whole output in the pull request body" % args.schema)
    if cite_found:
        print("ontology-pr: search the corpus with: python3 -I -B %s/tools/find.py --root palantir <words>" % args.corpus)
    if not table_found and not cite_found:
        print("ontology-pr: ok")
    return 1 if (table_found or cite_found) else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
