"""plan back <plan.json>: believes no report. take() judges the pieces of one answered lease, main() the whole."""
import json, os, re, shutil, subprocess, sys, tempfile, time
from pathlib import Path
from . import common, words
_STOP = re.compile(r"^STOP (\S+):\s*(.+?)\s*$")
_GIT_ID = ("-c", "user.name=plan", "-c", "user.email=plan@example.invalid", "-c", "gc.auto=0")
def _git(args, cwd=None, text=True, data=None):
    return subprocess.run(["git", *_GIT_ID, *args], cwd=cwd, check=True, capture_output=True, text=text, input=data)
def _walk(root):
    root = Path(root)
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        cur = Path(dirpath)
        if cur == root and ".git" in dirnames: dirnames.remove(".git")
        for name in list(dirnames):
            full = cur / name
            if full.is_symlink(): dirnames.remove(name); yield full.relative_to(root).as_posix(), full
        for name in filenames:
            if not (cur == root and name == ".git"): yield (cur / name).relative_to(root).as_posix(), cur / name
def _copy(src_root, dst_root, patterns=None):
    """Copies files under src_root (only those matching patterns when given), preserving symlinks and modes."""
    for rel, src in _walk(src_root):
        if patterns is None or common.owns(patterns, rel):
            dst = dst_root / rel; dst.parent.mkdir(parents=True, exist_ok=True)
            if src.is_symlink():
                if dst.is_symlink() or dst.is_file(): dst.unlink()
                os.symlink(os.readlink(src), dst)
            else: shutil.copy2(src, dst)
def _state_from(events, by_id):
    taken, red_counts, yours, red_pairs = set(), {}, set(), set()
    for e in events:
        kind, pid = e.get("event"), e.get("piece")
        if pid not in by_id: continue
        if kind == "taken": taken.add(pid)
        elif kind == "red": red_counts[pid] = red_counts.get(pid, 0) + 1; red_pairs.add((pid, e.get("lease")))
        elif kind == "yours": yours.add(pid)
    # Two red lines alone mean red_twice even after a crash between the second red and yours.
    return taken, red_counts, yours | {pid for pid, n in red_counts.items() if n >= 2}, red_pairs
def _record_red(state, pid, lease, code, detail, red_counts, yours):
    common.add(state, "red", piece=pid, lease=lease, code=code, detail=detail)
    red_counts[pid] = red_counts.get(pid, 0) + 1
    if red_counts[pid] >= 2 and pid not in yours: common.add(state, "yours", piece=pid, code="red_twice", detail=code); yours.add(pid)
def _run_first(testers, tree, test):
    for hand in testers:
        answer, tail = common.run_test(hand, str(tree), test)
        if answer != "not_run": return answer, tail
    return "not_run", ""
def _foreign_violation(state, plan, by_id, given, tree, tmp):
    """Compares the lease copy against a clean copy of base + stands_on by walking, never asking Git."""
    clean = Path(tmp) / "clean"; common.clean_copy(plan["repo"], plan["base"], clean)
    for pid in given["stands_on"]:
        if pid in by_id: common.lay(state, clean, by_id[pid])
    before, after = common.snapshot(clean), common.snapshot(tree)
    changed = sorted(p for p in before.keys() | after.keys() if before.get(p) != after.get(p))
    lease_files = [f for pid in given["pieces"] if pid in by_id for f in by_id[pid]["files"]]
    face_globs, buckets = common.faces(plan["repo"], plan["base"]), {"touched_test": [], "foreign_file": [], "touched_face": []}
    for rel in changed:
        if common.owns(plan["tests"], rel) or common.owns(plan["promises"], rel) or common.owns(plan["untouched"], rel): buckets["touched_test"].append(rel)
        elif after.get(rel, "").startswith("link ") or not common.owns(lease_files, rel): buckets["foreign_file"].append(rel)
        elif common.is_face(face_globs, rel): buckets["touched_face"].append(rel)
    return next(((code, ", ".join(paths)) for code, paths in buckets.items() if paths), (None, ""))
def _receipt_files(plan, whole):
    piece_pats = [f for p in plan["pieces"] for f in p["files"]]
    all_pats = piece_pats + plan["promises"] + plan["tests"] + plan["untouched"]
    def blob(rel):
        full = whole / rel
        if full.is_symlink():
            return _git(["hash-object", "-w", "--stdin"], cwd=plan["repo"], text=False, data=os.readlink(full).encode()).stdout.decode("ascii").strip()
        return _git(["hash-object", "-w", "--", str(full)], cwd=plan["repo"]).stdout.strip()
    whole_paths = [p for p in _git(["ls-tree", "-r", "-z", "--name-only", "HEAD"], cwd=whole).stdout.split("\0") if p]
    files = {rel: blob(rel) for rel in whole_paths if common.owns(all_pats, rel)}
    for rel in (p for p in _git(["ls-tree", "-r", "-z", "--name-only", plan["base"]], cwd=plan["repo"]).stdout.split("\0") if p):
        if common.owns(piece_pats, rel) and rel not in files: files[rel] = None
    return dict(sorted(files.items()))
def take(path, lease):
    """Judges each piece of this answered lease that is neither taken nor Opus', and writes red, taken or yours into the ledger.
    True, or False when no machine ran a test: then nothing was written about that piece, and it is judged again later."""
    state = Path(f"{path}.d"); plan, events = common.load_plan(path), common.ledger(state)
    given = next((e for e in events if e.get("event") == "given" and e.get("lease") == lease), None)
    if not given: return True
    by_id = {p["id"]: p for p in plan["pieces"]}
    taken, red_counts, yours, red_pairs = _state_from(events, by_id)
    todo = [p for p in plan["pieces"] if p["id"] in given["pieces"] and p["id"] not in taken and p["id"] not in yours and (p["id"], lease) not in red_pairs]
    if not todo: return True
    lease_dir, stops = state / lease, {}
    if (lease_dir / words.ANSWER).is_file():
        for line in (lease_dir / words.ANSWER).read_text(encoding="utf-8", errors="replace").splitlines():
            if (m := _STOP.match(line)) and m.group(1) not in stops: stops[m.group(1)] = m.group(2)
    still = []
    for piece in todo:
        if piece["id"] in stops: common.add(state, "yours", piece=piece["id"], code="stop", detail=stops[piece["id"]]); yours.add(piece["id"])
        else: still.append(piece)
    if not still: return True
    tree = lease_dir / words.TREE
    with tempfile.TemporaryDirectory() as tmp:
        code, detail = _foreign_violation(state, plan, by_id, given, tree, tmp)
        if code:
            for piece in still: _record_red(state, piece["id"], lease, code, detail, red_counts, yours)
            return True
        hands = common.load_hands()
        maker_machine = next((h["machine"] for h in hands if h["name"] == given["hand"]), None)
        testers = [h for h in hands if "tests" in h["can"] and h["machine"] != maker_machine]
        if not testers: return False
        for i, piece in enumerate(still):
            one = Path(tmp) / f"one_{i}"; common.clean_copy(plan["repo"], plan["base"], one)
            for pid in sorted(taken): common.lay(state, one, by_id[pid])
            for rel, full in list(_walk(one)):
                if common.owns(piece["files"], rel): full.unlink()
            _copy(tree, one, piece["files"]); common.commit_all(one)
            answer, tail = _run_first(testers, one, piece)
            if answer == "not_run": return False
            if answer == "green":
                # Write files before the ledger line so a crash between them is safely redone.
                dst = state / words.TAKEN / piece["id"]
                if dst.exists(): shutil.rmtree(dst)
                dst.mkdir(parents=True, exist_ok=True); _copy(tree, dst, piece["files"])
                common.add(state, "taken", piece=piece["id"], lease=lease); taken.add(piece["id"])
            else: _record_red(state, piece["id"], lease, "test_silent" if answer == "silent" else "test_red", tail, red_counts, yours)
    return True
def _finish(state, plan, digest, events, whole, sealed_dir):
    hands, by_id = common.load_hands(), {p["id"]: p for p in plan["pieces"]}
    given_by_lease, taken_lease = {e["lease"]: e for e in events if e.get("event") == "given"}, {}
    for e in events:
        if e.get("event") == "taken" and e.get("piece") in by_id and e["piece"] not in taken_lease: taken_lease[e["piece"]] = e["lease"]
    hm = {h["name"]: h["machine"] for h in hands}
    makers = {hm[given_by_lease[l]["hand"]] for l in taken_lease.values() if l in given_by_lease and given_by_lease[l]["hand"] in hm}
    all_testers = [h for h in hands if "tests" in h["can"]]
    testers = [h for h in all_testers if h["machine"] not in makers] or all_testers
    if not testers: return words.AGAIN
    common.clean_copy(plan["repo"], plan["base"], whole); base_commit = _git(["rev-parse", "HEAD"], cwd=whole).stdout.strip()
    for piece in plan["pieces"]: common.lay(state, whole, piece)
    # Empty the index before staging so Git cannot miss equal-length same-second changes.
    _git(["read-tree", "--empty"], cwd=whole); _git(["add", "-A", "-f"], cwd=whole)
    patch = _git(["diff", "--cached", "--binary", base_commit], cwd=whole, text=False).stdout
    common.commit_all(whole); failures = []
    for piece in plan["pieces"]:
        answer, tail = _run_first(testers, whole, piece)
        if answer == "not_run": return words.AGAIN
        if answer != "green": failures.append(f"{piece['id']}: {answer}\n{tail}")
    shutil.copytree(whole, sealed_dir, symlinks=True); _copy(plan["sealed"]["dir"], sealed_dir); common.commit_all(sealed_dir)
    answer, tail = _run_first(testers, sealed_dir, plan["sealed"])
    if answer == "not_run": return words.AGAIN
    if answer != "green": failures.append(f"sealed: {answer}\n{tail}")
    if failures: print("\n".join(failures), file=sys.stderr); return words.OPUS
    plans_dir = Path(os.environ.get("AP_PLANS_DIR") or words.PLANS_DIR); plans_dir.mkdir(parents=True, exist_ok=True)
    receipt_path = plans_dir / f"{digest}.json"
    receipt = {"digest": digest, "repository": common.repository(plan["repo"]), "base": plan["base"], "outcome": plan["outcome"],
               "at": time.time(), "files": _receipt_files(plan, whole)}
    (state / words.PATCH).write_bytes(patch); receipt_path.write_text(json.dumps(receipt, ensure_ascii=False), encoding="utf-8")
    common.add(state, "back", digest=digest, receipt=str(receipt_path)); return words.DONE
def main(path):
    """Judges unjudged answered leases, then checks the whole with sealed tests and writes back.patch and the receipt."""
    state = Path(f"{path}.d")
    with common.hold(state):
        plan, events = common.load_plan(path), common.ledger(state); digest = common.digest(plan)
        checked = [e for e in events if e.get("event") == "checked"]
        if not checked or checked[-1].get("digest") != digest: raise words.Refused([("not_checked", "plan")])
        if common.sealed_hash(plan["sealed"]["dir"]) != plan["sealed"]["sha256"]: raise words.Refused([("sealed_changed", "sealed.dir")])
        by_id, waiting = {p["id"]: p for p in plan["pieces"]}, set()
        answered = {e["lease"] for e in events if e.get("event") == "ended" and e.get("how") == "answered"}
        for given in (e for e in events if e.get("event") == "given" and e["lease"] in answered):
            if not take(path, given["lease"]):
                taken, _, yours, red_pairs = _state_from(common.ledger(state), by_id)
                waiting |= {p for p in given["pieces"] if p in by_id and p not in taken and p not in yours and (p, given["lease"]) not in red_pairs}
        events = common.ledger(state); taken, _, yours, _ = _state_from(events, by_id); not_taken = set(by_id) - taken
        if not_taken:
            if waiting and not (not_taken & yours) and not_taken <= waiting: return words.AGAIN
            raise words.Refused([("not_all_back", "plan")])
        with tempfile.TemporaryDirectory() as tmp:
            return _finish(state, plan, digest, events, Path(tmp) / "whole", Path(tmp) / "sealed")
