"""plan check <plan.json>: validates a plan's form, boundaries, reading and base test state before any hand runs. References: ../references/plan.md."""
import json, re, shutil, subprocess, tempfile
from pathlib import Path
from . import common, words
PLAN_KEYS = frozenset(("outcome", "repo", "base", "rows", "promises", "tests", "untouched", "pieces", "sealed", "read_by", "stop", "minutes", "back"))
PIECE_KEYS = frozenset(("id", "files", "after", "needs", "make", "test", "red", "green"))
SEALED_KEYS = frozenset(("dir", "sha256", "test", "red", "green"))
ID_RE, SHA_RE, SHA256_RE = re.compile(r"[a-z0-9-]+"), re.compile(r"[0-9a-f]{40}|[0-9a-f]{64}"), re.compile(r"[0-9a-f]{64}")
TEST_FAULTS = {"green": "test_not_red", "silent": "test_not_red", "elsewhere": "red_elsewhere", "not_run": "test_not_run"}
def _num(v): return isinstance(v, (int, float)) and not isinstance(v, bool)
def _nonempty(v): return isinstance(v, str) and bool(v.strip())
def _strs(v, need=False): return isinstance(v, list) and (not need or bool(v)) and all(isinstance(x, str) for x in v)
def _git(repo, *args): return subprocess.run(["git", *args], cwd=repo, capture_output=True, text=True)
def _doors(repo, base):
    res = _git(repo, "show", f"{base}:table.json")
    try: data = json.loads(res.stdout) if res.returncode == 0 else None
    except ValueError: return set()
    entries = data.get("doors", []) if isinstance(data, dict) else []
    return {e["file"] for e in entries if isinstance(e, dict) and isinstance(e.get("file"), str)}
def _check_form(plan, faults):
    """Collects form faults; skips secondary checks on mistyped fields so only plan_form is told for them."""
    faults.extend(("plan_form", k) for k in sorted(PLAN_KEYS ^ plan.keys()))
    checks = [("outcome", _nonempty), ("repo", _nonempty), ("base", lambda v: isinstance(v, str)), ("read_by", lambda v: isinstance(v, str)),
              ("minutes", lambda v: _num(v) and v > 0), *((k, _strs) for k in ("rows", "promises", "tests", "untouched"))]
    faults.extend(("plan_form", k) for k, ok in checks if k in plan and not ok(plan[k]))
    if "stop" in plan and not _strs(plan["stop"], True): faults.append(("plan_form" if not _strs(plan["stop"]) else "no_stop", "stop"))
    if "back" in plan and not _nonempty(plan["back"]): faults.append(("plan_form" if not isinstance(plan["back"], str) else "no_way_back", "back"))
    sealed = plan.get("sealed")
    if "sealed" in plan and not isinstance(sealed, dict): faults.append(("plan_form", "sealed"))
    elif isinstance(sealed, dict):
        faults.extend(("plan_form", f"sealed.{k}") for k in sorted(SEALED_KEYS ^ sealed.keys()))
        s_checks = [("dir", _nonempty), ("sha256", lambda v: isinstance(v, str) and bool(SHA256_RE.fullmatch(v))),
                    *((k, lambda v: _strs(v, True)) for k in ("test", "red", "green"))]
        faults.extend(("plan_form", f"sealed.{k}") for k, ok in s_checks if k in sealed and not ok(sealed[k]))
    pieces, seen_ids, all_ids = [], set(), set()
    if "pieces" in plan and not isinstance(plan["pieces"], list): faults.append(("plan_form", "pieces"))
    for idx, p in enumerate(plan["pieces"] if isinstance(plan.get("pieces"), list) else ()):
        if not isinstance(p, dict): faults.append(("plan_form", f"pieces.{idx}")); continue
        raw_id = p.get("id")
        if isinstance(raw_id, str): all_ids.add(raw_id)
        good_id = isinstance(raw_id, str) and bool(ID_RE.fullmatch(raw_id))
        where = f"pieces.{raw_id}" if good_id else f"pieces.{idx}"
        faults.extend(("plan_form", f"{where}.{k}") for k in sorted(PIECE_KEYS ^ p.keys()))
        if "id" in p and (not good_id or raw_id in seen_ids): faults.append(("plan_form", f"{where}.id"))
        elif good_id: seen_ids.add(raw_id)
        faults.extend(("plan_form", f"{where}.{k}") for k in ("files", "after", "needs") if k in p and not _strs(p[k]))
        if "make" in p and not isinstance(p["make"], str): faults.append(("plan_form", f"{where}.make"))
        bad = [k for k in ("test", "red", "green") if k in p and not _strs(p[k])]
        faults.extend(("plan_form", f"{where}.{k}") for k in bad)
        if not bad and {"test", "red", "green"} <= p.keys() and not all(p[k] for k in ("test", "red", "green")):
            faults.append(("piece_without_test", f"{where}.test"))
        pieces.append((where, p))
    return pieces, all_ids
def _check_rules(plan, pieces, all_ids, faults):
    graph = {p["id"]: (where, p["after"]) for where, p in pieces if isinstance(p.get("id"), str) and _strs(p.get("after"))}
    for pid, (where, deps) in graph.items():
        faults.extend(("after_unknown", f"{where}.after") for dep in deps if dep not in all_ids)
        seen, stack = set(), list(deps)
        while stack:
            cur = stack.pop()
            if cur == pid: faults.append(("after_unknown", f"{where}.after")); break
            if cur not in seen and cur in graph: seen.add(cur); stack.extend(graph[cur][1])
    owned = [(where, p["files"]) for where, p in pieces if _strs(p.get("files"))]
    for i, (where, files) in enumerate(owned):
        faults.extend(("file_owned_twice", f"{where}.files") for _, other in owned[i + 1:] if common.overlap(files, other))
        faults.extend((code, f"{where}.files") for k, code in (("tests", "owns_test"), ("promises", "owns_promise"), ("untouched", "owns_untouched"))
                      if _strs(plan.get(k)) and common.overlap(files, plan[k]))
    if _strs(plan.get("tests")):
        faults.extend(("test_not_held", f"{where}.test") for where, p in pieces
                      if _strs(p.get("test"), True) and not any(common.owns(plan["tests"], w) for w in p["test"]))
    sealed = plan.get("sealed")
    if isinstance(sealed, dict) and _nonempty(sealed.get("dir")):
        sdir, s_test, s_sha = Path(sealed["dir"]), sealed.get("test"), sealed.get("sha256")
        in_dir = lambda w: not Path(w).is_absolute() and ".." not in Path(w).parts and (sdir / w).is_file()
        if _strs(s_test, True) and not any(in_dir(w) for w in s_test): faults.append(("test_not_held", "sealed.test"))
        if _nonempty(plan.get("repo")) and sdir.resolve().is_relative_to(Path(plan["repo"]).resolve()): faults.append(("sealed_in_repository", "sealed.dir"))
        if isinstance(s_sha, str) and SHA256_RE.fullmatch(s_sha) and common.sealed_hash(sdir) != s_sha: faults.append(("sealed_changed", "sealed.sha256"))
def _check_repo_and_reading(plan, pieces, today, faults):
    repo, base, repo_name = plan.get("repo"), plan.get("base"), None
    if _nonempty(repo) and isinstance(base, str):
        is_dir = Path(repo).is_dir()
        cat = _git(repo, "cat-file", "-t", base) if is_dir and SHA_RE.fullmatch(base) else None
        if cat is not None and cat.returncode == 0 and cat.stdout.strip() == "commit":
            base_files = [line for line in _git(repo, "ls-tree", "-r", "--name-only", base).stdout.splitlines() if line]
            globs, doors = common.faces(repo, base), _doors(repo, base)
            for where, p in pieces:
                for pat in (p["files"] if _strs(p.get("files")) else ()):
                    face = any(common.owns([pat], f) and common.is_face(globs, f) for f in base_files) if pat.endswith("/**") else common.is_face(globs, pat)
                    if face: faults.append(("owns_face", f"{where}.files"))
                    if any(common.owns([pat], d) for d in doors): faults.append(("owns_door", f"{where}.files"))
        else: faults.append(("base_missing", "base"))
        if is_dir:
            repo_name = common.repository(repo)
            if repo_name is None: faults.append(("origin_missing", "repo"))
    if isinstance(plan.get("read_by"), str):
        try: lines = {line.rstrip() for line in Path(plan["read_by"]).read_text(encoding="utf-8").splitlines()}
        except (OSError, UnicodeDecodeError): faults.append(("not_read", today))
        else:
            seen = [line[6:].strip() for line in lines if line.startswith("Plan: ") and line[6:].strip()]
            if "Reader: opus" not in lines or "Verdict: ripe" not in lines or not seen: faults.append(("not_read", today))
            elif today not in seen: faults.append(("reading_stale", today))
    return repo_name
def _run_tests(hands, plan, pieces):
    """Runs each piece test on a clean base copy, and sealed tests on a clean base copy with sealed committed."""
    tester = next((h for h in hands if "tests" in h["can"]), None)
    jobs = [(f"{where}.test", p, False) for where, p in pieces] + [("sealed.test", plan["sealed"], True)]
    if tester is None: return [("test_not_run", where) for where, _, _ in jobs]
    faults = []
    with tempfile.TemporaryDirectory() as tmp:
        for i, (where, test, is_sealed) in enumerate(jobs):
            tree = Path(tmp) / f"t{i}"; common.clean_copy(plan["repo"], plan["base"], tree)
            if is_sealed: shutil.copytree(plan["sealed"]["dir"], tree, dirs_exist_ok=True, symlinks=True); common.commit_all(tree)
            answer, _ = common.run_test(tester, tree, test)
            if answer != "red": faults.append((TEST_FAULTS[answer], where))
    return faults
def main(path):
    plan = common.load_plan(path); today, faults = common.digest(plan), []
    pieces, all_ids = _check_form(plan, faults)
    _check_rules(plan, pieces, all_ids, faults)
    repo_name = _check_repo_and_reading(plan, pieces, today, faults)
    try: hands = common.load_hands()
    except words.Refused as refused: faults.extend(refused.faults); hands = []
    gemini = [h for h in hands if "gemini" in h["can"]]
    closed = repo_name in words.PUPILS or any(repo_name in {n.lower() for n in h["never"]} for h in gemini)
    # Not what a piece says it needs, but who could take it: one that needs nothing special goes to any hand.
    if closed and any("gemini" in p["needs"] or any(set(p["needs"]) <= set(h["can"]) for h in gemini) for _, p in pieces if _strs(p.get("needs"))):
        faults.append(("pupils_data", "repo"))
    if faults: raise words.Refused(faults)
    test_faults = _run_tests(hands, plan, pieces)
    if test_faults: raise words.Refused(test_faults)
    common.add(str(path) + ".d", "checked", digest=today); print(f"ready {today}"); return words.DONE
