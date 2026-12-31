"""What check, out and back share: reading a plan and the hands, a clean copy and what lies in it, one run of a test, the ledger."""
import fcntl, hashlib, io, json, os, re, shutil, stat, subprocess, tarfile, time
from pathlib import Path
from . import words
_GITHUB = re.compile(r"^(?:(?:https|git)://|ssh://(?:[^@/]+@)?|git@)github\.com[:/]([^/\s]+)/([^/\s]+?)(?:\.git)?/?$", re.IGNORECASE)
_GIT_ID = ("-c", "user.name=plan", "-c", "user.email=plan@example.invalid", "-c", "gc.auto=0")
def _git(args, cwd=None, check=True, text=True):
    return subprocess.run(["git", *_GIT_ID, *args], cwd=cwd, check=check, capture_output=True, text=text)
def _sha256(path):
    digest = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""): digest.update(chunk)
    return digest.hexdigest()
def _num(v): return isinstance(v, (int, float)) and not isinstance(v, bool)
def _strs(v, need=False): return isinstance(v, list) and (not need or bool(v)) and all(isinstance(x, str) for x in v)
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
def _glob_re(glob):
    out, i, n = [], 0, len(glob)
    while i < n:
        if glob.startswith("**/", i): out.append("(?:.*/)?"); i += 3
        elif glob[i:] == "/**": out.append("/.+"); i = n
        elif glob[i] == "*": out.append("[^/]*"); i += 1
        else: out.append(re.escape(glob[i])); i += 1
    return re.compile("^" + "".join(out) + r"\Z")
def _valid_hand(h):
    if not isinstance(h, dict): return False
    base = (isinstance(h.get("name"), str) and bool(h["name"]) and isinstance(h.get("machine"), str) and bool(h["machine"])
            and _strs(h.get("can")) and _strs(h.get("never")) and type(h.get("at_once")) is int and h["at_once"] >= 0
            and _strs(h.get("test"), True) and _num(h.get("test_seconds")) and h["test_seconds"] > 0
            and (h.get("until") is None or _num(h.get("until"))) and _num(h.get("won_an_hour")) and h["won_an_hour"] >= 0)
    return base and (h["at_once"] == 0 or (_strs(h.get("make"), True) and isinstance(h.get("request"), dict)
                     and isinstance(h.get("one"), dict) and isinstance(h.get("many"), dict) and _num(h.get("slack_seconds")) and h["slack_seconds"] >= 0))
def load_plan(path):
    """The plan as a dict. Refused plan_form (where: "plan") when the file is not one JSON object."""
    try: data = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError): raise words.Refused([("plan_form", "plan")])
    if not isinstance(data, dict): raise words.Refused([("plan_form", "plan")])
    return data
def digest(plan):
    """SHA-256 (hex) of the plan without "read_by", as JSON with sorted keys, separators "," and ":", ensure_ascii False, UTF-8."""
    body = {k: v for k, v in plan.items() if k != "read_by"}
    return hashlib.sha256(json.dumps(body, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode("utf-8")).hexdigest()
def owns(patterns, path):
    """Whether one of the patterns names the path. A pattern is an exact path, or `dir/**`: everything below dir, never dir itself."""
    return any((path.startswith(p[:-2]) and path != p[:-2]) if p.endswith("/**") else path == p for p in patterns)
def overlap(ours, theirs):
    """Whether some path could be named by both lists of patterns (exact paths and `dir/**`)."""
    return any((a[:-2].startswith(b[:-2]) or b[:-2].startswith(a[:-2])) if a.endswith("/**") and b.endswith("/**")
               else (owns([a], b) or owns([b], a)) for a in ours for b in theirs)
def is_face(globs, path):
    """Globs of the policy's kind: `**/` any directories or none, a last `/**` everything below, `*` a part of one name."""
    return any(_glob_re(glob).match(path) for glob in globs)
def faces(repo, base):
    """The globs of what a person sees: front_end.paths of the policy file, and "paths" of ci/front-end.json at base when it is there."""
    policy = Path(os.environ.get("AP_POLICY_FILE") or words.POLICY)
    globs = list(json.loads(policy.read_text(encoding="utf-8")).get("front_end", {}).get("paths", [])) if policy.is_file() else []
    if _git(["cat-file", "-e", f"{base}:ci/front-end.json"], cwd=repo, check=False).returncode == 0:
        globs += json.loads(_git(["show", f"{base}:ci/front-end.json"], cwd=repo).stdout).get("paths", [])
    return list(dict.fromkeys(globs))
def load_hands():
    """The hands of AP_HANDS_FILE, else of ../../assets/hands.json, in their order, without those whose "until" has passed. Refused hands_form
    (where: "hands", or the name of the line)."""
    path = Path(os.environ["AP_HANDS_FILE"]) if os.environ.get("AP_HANDS_FILE") else Path(__file__).resolve().parents[2] / "assets" / "hands.json"
    try: data = json.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, ValueError): raise words.Refused([("hands_form", "hands")])
    if not isinstance(data, dict) or not isinstance(data.get("hands"), list): raise words.Refused([("hands_form", "hands")])
    faults = [("hands_form", h["name"] if isinstance(h, dict) and isinstance(h.get("name"), str) and h["name"] else "hands")
              for h in data["hands"] if not _valid_hand(h)]
    if faults: raise words.Refused(faults)
    now = time.time()
    return [h for h in data["hands"] if h["until"] is None or h["until"] > now]
def repository(repo):
    """owner/name of the remote `origin` when it is a GitHub address, in small letters, else None."""
    result = _git(["remote", "get-url", "origin"], cwd=repo, check=False)
    match = _GITHUB.match(result.stdout.strip()) if result.returncode == 0 else None
    return f"{match.group(1)}/{match.group(2)}".lower() if match else None
def clean_copy(repo, base, dest):
    """Makes dest: a Git repository with exactly the files of base, one commit, the same `origin`, and no other object, branch or file of repo."""
    target = Path(dest); target.mkdir(parents=True)
    with tarfile.open(fileobj=io.BytesIO(_git(["archive", "--format=tar", base], cwd=repo, text=False).stdout), mode="r:") as tar:
        tar.extractall(target, **({"filter": "tar"} if hasattr(tarfile, "tar_filter") else {}))
    _git(["init", "-q", "-b", "main"], cwd=target)
    origin = _git(["remote", "get-url", "origin"], cwd=repo, check=False)
    if origin.returncode == 0 and origin.stdout.strip(): _git(["remote", "add", "origin", origin.stdout.strip()], cwd=target)
    commit_all(target)
def commit_all(tree):
    """All that lies in a copy becomes its one commit, also what .gitignore names. The index is emptied first (git read-tree --empty): Git else
    trusts size and time, and loses a change of the same length made within the same second."""
    _git(["read-tree", "--empty"], cwd=tree); _git(["add", "-A", "-f"], cwd=tree)
    commit_id = _git(["commit-tree", _git(["write-tree"], cwd=tree).stdout.strip(), "-m", "base"], cwd=tree).stdout.strip()
    _git(["update-ref", "HEAD", commit_id], cwd=tree)
def lay(state, tree, piece):
    """Puts the files of this taken piece (a dict of the plan) into the tree: what the tree has of the piece's own files goes, then
    <state>/taken/<id>/ is copied over it, modes too."""
    tree_root, src_root = Path(tree), Path(state) / words.TAKEN / piece["id"]
    for rel, full in _walk(tree_root):
        if owns(piece["files"], rel): full.unlink()
    if not src_root.is_dir(): return
    for rel, full in _walk(src_root):
        dst = tree_root / rel; dst.parent.mkdir(parents=True, exist_ok=True)
        if full.is_symlink():
            if dst.is_symlink() or dst.is_file(): dst.unlink()
            os.symlink(os.readlink(full), dst)
        else: shutil.copy2(full, dst)
def snapshot(directory):
    """{path: "<mode> <sha256>"} of every file below the directory but .git, found by walking and never by asking Git, so that an ignored
    file is seen too. A link is "link <its target>". The mode is 755 when the owner may run it, else 644."""
    return {rel: (f"link {os.readlink(full)}" if full.is_symlink() else f"{'755' if full.lstat().st_mode & stat.S_IXUSR else '644'} {_sha256(full)}")
            for rel, full in _walk(directory)}
def sealed_hash(directory):
    """As `cd <dir> && find . -type f -printf '%P\\n' | LC_ALL=C sort | xargs -d '\\n' sha256sum | sha256sum` gives it; None without a file."""
    entries = sorted((rel, _sha256(full)) for rel, full in _walk(directory) if not full.is_symlink() and full.is_file())
    return hashlib.sha256("".join(f"{h}  {p}\n" for p, h in entries).encode("utf-8")).hexdigest() if entries else None
def run_test(hand, directory, test):
    """One run of test["test"] in the directory by the hand: its "test" words, then <directory> --timeout <test_seconds> -- <command>.
    (answer, last 40 lines), standard output and error together, each line compared whole without the blanks at its end:
    not_run    exit 75
    green      exit 0, every line of test["green"], no line of test["red"]
    silent     exit 0, but not green
    red        another exit, every line of test["red"]
    elsewhere  everything else"""
    cmd = [*hand["test"], str(directory), "--timeout", str(int(hand["test_seconds"])), "--", *test["test"]]
    proc = subprocess.run(cmd, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    lines = proc.stdout.splitlines(); seen = {line.rstrip() for line in lines}
    if proc.returncode == 75: answer = "not_run"
    elif proc.returncode == 0: answer = "green" if all(x in seen for x in test["green"]) and not any(x in seen for x in test["red"]) else "silent"
    else: answer = "red" if all(x in seen for x in test["red"]) else "elsewhere"
    return answer, "\n".join(lines[-40:])
def hold(state):
    """An open file that locks the state's directory (flock, never waiting) until it is closed or this process dies; no child inherits it. Refused
    already_out (where: "plan") while another one lives."""
    folder = Path(state); folder.mkdir(parents=True, exist_ok=True)
    lock = os.fdopen(os.open(folder / ".lock", os.O_CREAT | os.O_RDWR | os.O_CLOEXEC, 0o600), "r+")
    try: fcntl.flock(lock.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError: lock.close(); raise words.Refused([("already_out", "plan")])
    return lock
def ledger(state):
    """The events of <state>/ledger.jsonl in their order; [] without a file. A last line cut by a crash is no event."""
    path = Path(state) / words.LEDGER
    if not path.exists(): return []
    events = []
    with open(path, "r", encoding="utf-8", errors="replace") as handle:
        for line in handle:
            if not line.endswith("\n"): break
            try: event = json.loads(line)
            except ValueError: continue
            if isinstance(event, dict): events.append(event)
    return events
def add(state, event, **members):
    """Adds one event with "at", on the disk (fsync) when it returns; makes the directory; a cut last line is ended first, never joined."""
    folder = Path(state); folder.mkdir(parents=True, exist_ok=True)
    line = json.dumps({"at": time.time(), "event": event, **members}, ensure_ascii=False) + "\n"
    with open(folder / words.LEDGER, "a+b") as handle:
        handle.seek(0, os.SEEK_END)
        if handle.tell() > 0:
            handle.seek(-1, os.SEEK_END)
            if handle.read(1) != b"\n": handle.write(b"\n")
        handle.write(line.encode("utf-8")); handle.flush(); os.fsync(handle.fileno())
