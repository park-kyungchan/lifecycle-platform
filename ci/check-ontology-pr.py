#!/usr/bin/env python3
"""Check a pull request that changes ontology/work.schema.json.
Usage: python3 -I -B ci/check-ontology-pr.py --pr-body-env <VAR> [--schema <path>]
    [--base-ref <ref> | --base-schema <path>] [--corpus <dir>]
Checks the ontology/try table. With a base schema (--base-ref, --base-schema, or BASE_SHA),
prints the non-blocking structural change class ('ordinary' only for allowlisted harmless
differences; 'authority' with JSON pointers otherwise) and refuses (exit 1) added or
non-description-changed constructs lacking a valid palantir/docs/ line range."""
import argparse, hashlib, json, os, re, subprocess, sys
from pathlib import Path

HEADER, SEPARATOR = "| what | name | result | base | candidate |", "| --- | --- | --- | --- | --- |"
LAST = (r"ontology-try: (?P<state>complete|incomplete); candidate work@\d+ sha256 (?P<sha256>[0-9a-f]{64}); rows (?P<rows>\d+); "
        r"plan changes \d+; differences \d+; errors (?P<errors>\d+)")
# The last line of a trial, with the table when one stands directly before it: only blank lines may lie between them.
TRIAL = re.compile(r"^(?:%s\n%s\n(?P<table>(?:\|(?:[^|\n]*\|){5}\n)+)\n*)?%s$" % (re.escape(HEADER), re.escape(SEPARATOR), LAST), re.MULTILINE)
DEFAULT_CORPUS = "/root/workspace/external/reference-docs"
CITE_SECTIONS = ("object_types", "link_types", "action_types", "functions", "interfaces")
PROSE_KEYS = frozenset(("description", "example"))
CRIT_KEYS = frozenset(("code", "message", "all", "any", "none", "blocking", "on_fail", "severity"))
FENCE_OPEN_RE = re.compile(r"^[ \t]*(`{3,}|~{3,})")
DOCS_REF_RE = re.compile(r"(?<![A-Za-z0-9_./-])(?:/root/workspace/external/reference-docs/)?(?P<fpath>palantir/docs/[A-Za-z0-9_./-]+\.md)(?::(?P<range>[0-9A-Za-z_-]*))?(?![A-Za-z0-9_:-])")
RANGE_RE = re.compile(r"^(?P<a>[0-9]+)(?:-(?P<b>[0-9]+))?$")

def problems(body, digest):
    text = "\n".join(line.strip() for line in body.splitlines())
    trials = list(TRIAL.finditer(text))
    if not trials:
        return ["trial_incomplete: the body does not hold the last line of ontology/try"] if HEADER in text.split("\n") else ["table_missing: the body holds no table of ontology/try"]
    tried = [t for t in trials if t["sha256"] == digest]
    if not tried: return ["another_schema: the table is of sha256 %s, the schema of this commit is %s" % (trials[-1]["sha256"], digest)]
    trial = tried[-1]
    if not trial["table"]: return ["table_missing: no table of ontology/try stands directly before the last line that names this schema"]
    if trial["table"].count("\n") != int(trial["rows"]): return ["table_cut: the table holds %d rows, its last line counts %s" % (trial["table"].count("\n"), trial["rows"])]
    if trial["state"] != "complete": return ["trial_incomplete: the time limit left submissions out; a higher --limit gives them time"]
    return ["candidate_errors: %s rows are errors, on the candidate alone or on both sides" % trial["errors"]] if trial["errors"] != "0" else []

def parse_schema(raw, label):
    try: data = json.loads(raw.decode("utf-8"))
    except (UnicodeDecodeError, ValueError) as error: raise ValueError("cannot parse %s: %s" % (label, type(error).__name__))
    if not isinstance(data, dict): raise ValueError("%s is not a JSON object" % label)
    return data

def load_git_schema(schema_path, ref):
    if ref.startswith("-"): raise ValueError("invalid base ref %r" % ref)
    resolved = Path(schema_path).resolve()
    git = lambda cwd, *a, text=False: subprocess.run(["git", "-C", str(cwd), *a], capture_output=True, text=text)
    top = git(resolved.parent if resolved.parent.is_dir() else Path.cwd(), "rev-parse", "--show-toplevel", text=True)
    if top.returncode != 0: raise ValueError("cannot locate git repository for %s" % schema_path)
    root = Path(top.stdout.strip()).resolve()
    rel = resolved.relative_to(root).as_posix()
    if git(root, "rev-parse", "--verify", "%s^{commit}" % ref).returncode != 0: raise ValueError("cannot resolve base ref %s" % ref)
    if git(root, "cat-file", "-e", "%s:%s" % (ref, rel)).returncode != 0: return {}
    shown = git(root, "show", "%s:%s" % (ref, rel))
    if shown.returncode != 0: raise ValueError("cannot read %s:%s" % (ref, rel))
    return parse_schema(shown.stdout, "%s:%s" % (ref, rel))

def ptr(base_ptr, token): return "%s/%s" % (base_ptr, str(token).replace("~", "~0").replace("/", "~1"))

def is_blocking_criterion(crit):
    return (isinstance(crit, dict) and set(crit).issubset(CRIT_KEYS) and isinstance(crit.get("code"), str) and bool(crit["code"].strip())
            and isinstance(crit.get("message"), str) and crit.get("blocking", True) is True and crit.get("on_fail", "block") == "block"
            and crit.get("severity", "block") in ("block", "error") and any(isinstance(crit.get(k), list) and crit[k] for k in ("all", "any", "none")))

def diff_indexes(old_present, bv, new_present, hv, path, ptrs):
    if not new_present or (not old_present and not isinstance(hv, (dict, list))): ptrs.append(path)
    elif not old_present: return
    elif isinstance(bv, dict) and isinstance(hv, dict): ptrs.extend(ptr(path, k) for k in sorted(bv) if k not in hv or bv[k] != hv[k])
    elif not (isinstance(bv, list) and isinstance(hv, list) and len(hv) >= len(bv) and hv[:len(bv)] == bv): ptrs.append(path)

def diff_criteria(old_present, bv, new_present, hv, path, ptrs):
    bc = bv if old_present else []
    if not new_present or not isinstance(bc, list) or not isinstance(hv, list): return ptrs.append(path)
    pos, matched = 0, set()
    for i, bitem in enumerate(bc):
        found = next((j for j in range(pos, len(hv)) if bitem == hv[j] or (
            isinstance(bitem, dict) and isinstance(hv[j], dict) and isinstance(bitem.get("message"), str) and isinstance(hv[j].get("message"), str)
            and {k: v for k, v in bitem.items() if k != "message"} == {k: v for k, v in hv[j].items() if k != "message"})), None)
        if found is None: ptrs.append(ptr(path, i))
        else: matched.add(found); pos = found + 1
    ptrs.extend(ptr(path, j) for j, hitem in enumerate(hv) if j not in matched and not is_blocking_criterion(hitem))

def diff_prose(old, new, path, ptrs, allow_title=False, sub_map=None, opt_prop=False, indexes=False, criteria=False):
    for k in sorted(old.keys() | new.keys()):
        if k in old and k in new and old[k] == new[k]: continue
        kp = ptr(path, k)
        if (k in PROSE_KEYS or (allow_title and k == "title")) and k in new and isinstance(new[k], str) and (k not in old or isinstance(old[k], str)): continue
        if indexes and k == "indexes": diff_indexes(k in old, old.get(k), k in new, new.get(k), kp, ptrs)
        elif k == sub_map and k in old and k in new:
            diff_map(old[k], new[k], kp, ptrs, on_add=(lambda _, v, _p, _ps: isinstance(v, dict) and v.get("required", False) is False) if opt_prop else None)
        elif criteria and k == "submission_criteria": diff_criteria(k in old, old.get(k), k in new, new.get(k), kp, ptrs)
        else: ptrs.append(kp)

def diff_map(old, new, path, ptrs, on_add=None, on_edit=diff_prose):
    if not isinstance(old, dict) or not isinstance(new, dict): return ptrs.append(path)
    for k in sorted(old.keys() | new.keys()):
        if k in old and k in new and old[k] == new[k]: continue
        kp = ptr(path, k)
        if k not in old:
            if not (on_add and on_add(k, new[k], kp, ptrs)): ptrs.append(kp)
        elif k not in new or not isinstance(old[k], dict) or not isinstance(new[k], dict): ptrs.append(kp)
        else: on_edit(old[k], new[k], kp, ptrs)

def change_class(base, head):
    """Classify a schema diff structurally; only explicit harmless kinds are ordinary."""
    ptrs, fn_refs, link_names = [], None, None
    def add_link(_, val, _p, _ps):
        nonlocal link_names
        if not isinstance(val, dict): return False
        if link_names is None:
            link_names = {v for ln in (base.get("link_types") or {}).values() if isinstance(ln, dict) and isinstance(ln.get("names"), dict) for k in ("forward", "reverse") if isinstance(v := ln["names"].get(k), str)}
        names = val.get("names") if isinstance(val.get("names"), dict) else {}
        return not any(names.get(k) in link_names for k in ("forward", "reverse"))
    def add_obj(_, val, kp, ps):
        if not isinstance(val, dict): return False
        if val.get("implements"): ps.append(ptr(kp, "implements"))
        elif isinstance(val.get("owner"), dict) or val.get("owner") == "source": ps.append(ptr(kp, "owner"))
        return True
    def add_fn(name, val, _p, _ps):
        nonlocal fn_refs
        if not isinstance(val, dict): return False
        if fn_refs is None:
            fn_refs = {f for s in (base, head) for g in (s.get("grants") if isinstance(s.get("grants"), list) else ()) if isinstance(g, dict) and isinstance(g.get("functions"), list) for f in g["functions"] if isinstance(f, str)}
            stack = [s["action_types"] for s in (base, head) if isinstance(s.get("action_types"), dict)]
            while stack:
                node = stack.pop()
                if isinstance(node, dict):
                    for k, v in node.items(): fn_refs.add(v) if k in ("fn", "function") and isinstance(v, str) else stack.append(v)
                elif isinstance(node, list): stack.extend(node)
        # Outside a role-checked domain (schema-language.md R30), every function is callable without a grant (fn.md R21).
        hg = head.get("grants")
        return name not in fn_refs and not (isinstance(hg, list) and bool(hg) and not any(isinstance(g, dict) and ("role" in g or "functions" in g) for g in hg))
    # Added views are excluded because ont render has no export mode and renders restricted properties (read-sql.md R44).
    sections = {
        "value_types": (lambda _, v, _p, _ps: isinstance(v, dict), diff_prose),
        "link_types": (add_link, diff_prose), "views": (None, diff_prose),
        "interfaces": (None, lambda o, n, p, ps: diff_prose(o, n, p, ps, sub_map="properties")),
        "functions": (add_fn, lambda o, n, p, ps: diff_prose(o, n, p, ps, sub_map="parameters")),
        "object_types": (add_obj, lambda o, n, p, ps: diff_prose(o, n, p, ps, allow_title=True, sub_map="properties", opt_prop=True, indexes=True)),
        "action_types": (None, lambda o, n, p, ps: diff_prose(o, n, p, ps, sub_map="parameters", criteria=True)),
    }
    for top in sorted(base.keys() | head.keys()):
        if top in base and top in head and base[top] == head[top]: continue
        p, bv, hv = ptr("", top), base.get(top), head.get(top)
        if top not in head: ptrs.append(p)
        elif top == "version":
            if not (type(bv) is int and type(hv) is int and hv > bv): ptrs.append(p)
        elif top == "indexes": diff_indexes(top in base, bv, True, hv, p, ptrs)
        elif top in sections: diff_map(bv if top in base else {}, hv, p, ptrs, *sections[top])
        else: ptrs.append(p)
    return ("authority", ptrs) if ptrs else ("ordinary", [])

def strip_description(value):
    if isinstance(value, dict): return {k: strip_description(v) for k, v in value.items() if not (k == "description" and isinstance(v, str))}
    return [strip_description(x) for x in value] if isinstance(value, list) else value

def changed_constructs(base, head):
    out = []
    for section in CITE_SECTIONS:
        bs, hs = base.get(section) or {}, head.get(section) or {}
        if not isinstance(bs, dict) or not isinstance(hs, dict): raise ValueError("%s is not a JSON object" % section)
        out.extend((section, name) for name in sorted(hs) if name not in bs or strip_description(bs[name]) != strip_description(hs[name]))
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
    if not constructs: return []
    docs_root = (Path(corpus_dir) / "palantir" / "docs").resolve() if (Path(corpus_dir) / "palantir" / "docs").is_dir() else None
    patterns = {k: re.compile(r"(?<![A-Za-z0-9_.])(?:%s\.)?%s(?![A-Za-z0-9_])" % (re.escape(k[0]), re.escape(k[1]))) for k in constructs}
    refs_by_key, fence_char, fence_len = {k: [] for k in constructs}, None, 0
    for line in body.splitlines():
        if fence_char is not None:
            stripped = line.lstrip(" \t")
            if stripped.startswith(fence_char * fence_len) and stripped.strip(fence_char + " \t") == "": fence_char, fence_len = None, 0
            continue
        if fence := FENCE_OPEN_RE.match(line): fence_char, fence_len = fence.group(1)[0], len(fence.group(1)); continue
        if not (refs := list(DOCS_REF_RE.finditer(line))): continue
        # Mask citation spans so construct names inside paths do not count as construct references.
        masked = DOCS_REF_RE.sub(lambda m: " " * (m.end() - m.start()), line)
        for key, pattern in patterns.items():
            if pattern.search(masked): refs_by_key[key].extend(refs)
    found, cache = [], {}
    for key in constructs:
        label, refs = "%s.%s" % key, refs_by_key[key]
        if not refs: found.append("citation_missing: %s lacks a palantir/docs/ line range" % label); continue
        found.extend(dict.fromkeys("%s: %s: %s" % (code, label, text) for ref in refs if (err := validate_ref(ref, corpus_dir, docs_root, cache)) is not None for code, text in (err,)))
    return found

def main(argv):
    parser = argparse.ArgumentParser(description="Check a pull request that changes ontology/work.schema.json.")
    parser.add_argument("--pr-body-env", required=True); parser.add_argument("--schema", default="ontology/work.schema.json")
    group = parser.add_mutually_exclusive_group(); group.add_argument("--base-ref"); group.add_argument("--base-schema")
    parser.add_argument("--corpus", default=DEFAULT_CORPUS)
    args = parser.parse_args(argv)
    base_ref = args.base_ref if args.base_ref is not None else (os.environ.get("BASE_SHA") or None)
    try:
        raw = Path(args.schema).read_bytes()
        base_data = parse_schema(Path(args.base_schema).read_bytes(), args.base_schema) if args.base_schema is not None else (load_git_schema(args.schema, base_ref) if base_ref else None)
        head_data = parse_schema(raw, args.schema) if base_data is not None else None
        cls_info = (change_class(base_data, head_data), changed_constructs(base_data, head_data)) if base_data is not None else None
    except (OSError, ValueError) as error:
        print("ontology-pr: %s" % error, file=sys.stderr); return 2
    body = os.environ.get(args.pr_body_env, "")
    table_found, cite_found = problems(body, hashlib.sha256(raw).hexdigest()), []
    if cls_info is not None:
        (label, ptrs), constructs = cls_info
        print("ontology-pr: class: %s" % ("authority (%s)" % ", ".join(ptrs) if label == "authority" else "ordinary"))
        cite_found = citation_problems(body, constructs, args.corpus)
    for problem in table_found + cite_found: print("ontology-pr: " + problem)
    if table_found: print("ontology-pr: run ontology/try %s on the host and put its whole output in the pull request body" % args.schema)
    if cite_found: print("ontology-pr: search the corpus with: python3 -I -B %s/tools/find.py --root palantir <words>" % args.corpus)
    if not table_found and not cite_found: print("ontology-pr: ok")
    return 1 if (table_found or cite_found) else 0

if __name__ == "__main__": sys.exit(main(sys.argv[1:]))
