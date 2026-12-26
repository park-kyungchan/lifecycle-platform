#!/usr/bin/env python3
"""CLI tests for the keep rules of scripts/ap-archive (names N, repos G, session-records 2, protected repos P,
rebuildable 3, unchanged uploads 4, counts and closed store params 5). No network, scratch dirs only."""
import datetime
import gzip
import hashlib
import json
import os
import shutil
import stat
import subprocess
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(REPO, "scripts", "ap-archive")
NOW_ISO = "2026-12-11T14:00:00Z"
OLD_TS = int(datetime.datetime(2026, 11, 1, 0, 0, tzinfo=datetime.timezone.utc).timestamp())
PROTECTED_WORDS = ("edu", "phone", "acad", "academy", "education")
PRUNE_56_KEYS = frozenset({
    "archive", "owner_word", "deleted", "bytes_freed", "kept_changed", "kept_open",
    "kept_with_session", "already_absent", "unresolved_hold_count", "client", "agent",
})
CLOSE_56_KEYS = frozenset({
    "archive", "owner_word", "kept_changed", "kept_open", "kept_with_session",
    "already_absent", "unresolved_hold_count", "agent",
})

FAKE_RCLONE = r"""#!/usr/bin/env bash
verb=$1; dir() { printf '%s/remote/%s' "$FAKE_DIR" "${1/:/\/}"; }
case "$verb" in
  lsjson)
    d=$(dir "${!#}"); [ -d "$d" ] || exit 3
    python3 -I -c '
import hashlib, json, os, sys
d = sys.argv[1]; out = []
for n in sorted(os.listdir(d)):
    data = open(os.path.join(d, n), "rb").read()
    out.append({"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream",
                "ModTime": "2026-12-11T00:00:00Z", "IsDir": False,
                "Hashes": {"md5": hashlib.md5(data).hexdigest()}, "ID": "id-" + n})
print(json.dumps(out))
' "$d" ;;
  rcat)
    f=$(dir "$2"); mkdir -p "${f%/*}"; cat > "$f" ;;
  cat)
    cat -- "$(dir "$2")" ;;
  *) exit 9 ;;
esac
"""

FAKE_GPG = r"""#!/usr/bin/env bash
export LC_ALL=C
home=""; rf=""; mode=""; key=""
while [ $# -gt 0 ]; do
  case "$1" in
    --homedir) home=$2; shift ;; --recipient-file) rf=$2; shift ;;
    --encrypt) mode=enc ;; --decrypt) mode=dec ;; --import) mode=imp; key=$2; shift ;;
    --version) mode=ver ;;
  esac; shift
done
if [ "$mode" = ver ]; then echo "gpg (GnuPG) 2.4.4-fake"; exit 0; fi
[ -d "$home" ] && [ "$(stat -c %a "$home")" = 700 ] && [[ "$home" == /dev/shm/* ]] || exit 9
case "$mode" in
  enc)
    printf '\205\000\014\003\063\017\014\353\256\344\147\126\001\000\000\322\340\001FAKEPGP %s\n' \
      "$(sha256sum < "$rf" | cut -d' ' -f1)"
    tr '\000-\377' '\200-\377\000-\177' ;;
  imp) cp -- "$key" "$home/imported" ;;
  dec)
    python3 -I -c '
import sys
want = open(sys.argv[1], "rb").read().decode().strip().removeprefix("KEY ")
data = sys.stdin.buffer.read()
p = data.find(b"FAKEPGP "); nl = data.find(b"\n", p) if p >= 0 else -1
if p < 0 or nl < 0 or data[p:nl] != f"FAKEPGP {want}".encode(): sys.exit(2)
rot = bytes((b + 128) % 256 for b in range(256))
sys.stdout.buffer.write(data[nl+1:].translate(rot))
' "$home/imported" || exit 2 ;;
  *) exit 9 ;;
esac
"""

FAKE_ONT = r"""#!/usr/bin/env -S python3 -I
import json, os, sys
d = os.environ["FAKE_DIR"]
args = sys.argv[1:]
raw = sys.stdin.read()
with open(os.path.join(d, "ont-bodies.log"), "a") as f:
    f.write(json.dumps({"args": args, "body": json.loads(raw)}) + "\n")
body = json.loads(raw)
NS = {"instance": "vps://palantirkc", "account": "root"}
wp, ap = os.path.join(d, "words.json"), os.path.join(d, "applied.json")
words = json.load(open(wp)) if os.path.exists(wp) else []
def ident(k): return {"object_type": "owner_word", "namespace": NS, "native_key": k}
def fields(w):
    v = lambda x: {"kind": "value", "value": x} if x is not None else {"kind": "absent"}
    return {"status": v(w["status"]), "act_class": v(w["act_class"]), "target": v(w.get("target")), "request": v(None)}
def answer(result):
    sv = int(os.environ.get("FAKE_SCHEMA_VER", "55"))
    out = {"status": "ok", "result": result}
    if sv >= 56: out["schema"] = {"work": {"version": sv}}
    print(json.dumps(out)); sys.exit(0)
def refused(code):
    print(json.dumps({"status": "refused", "code": code, "hint": "h"})); sys.exit(2)
if args == ["search"]:
    ot = body.get("object_type")
    if ot in ("intent", "hold"):
        answer({"objects": [], "basis": {"qualified": True}, "continuation": None})
    answer({"objects": [{"id": ident(w["key"]), "title": w["act_class"],
                         "head": {"revision": "r1", "fields": fields(w)}} for w in words],
            "basis": {"qualified": True}, "continuation": None})
if args == ["get"]:
    if body.get("id", {}).get("object_type") == "offload_archive":
        answer({"objects": []})
    found = [w for w in words if body["id"] == ident(w["key"])]
    if not found: refused("unavailable")
    answer({"objects": [{"id": body["id"], "head": "r1",
                         "observations": [{"revision": "r1", "fields": fields(found[0])}]}]})
if args[:2] in (["action", "validate"], ["action", "apply"]) and len(args) == 4 and args[2] == "--client":
    is_apply = args[1] == "apply"
    atype = body.get("action_type")
    if atype == "use_owner_word":
        p = body["parameters"]
        w = next((w for w in words if p["owner_word"] == ident(w["key"])), None)
        ok = w is not None and w["status"] == "granted" and w["act_class"] == p["act_class"] and w.get("target") == p["target"]
    elif atype == "prune_offload_archive":
        p = body["parameters"]
        w = next((w for w in words if p["owner_word"] == ident(w["key"])), None)
        ok = w is not None and w["status"] == "granted"
    elif atype == "close_offload_archive":
        p = body["parameters"]; ok = True; w = None
    else:
        refused("unknown_action")
    if not is_apply:
        answer({"valid": ok, "criteria": [] if ok else [{"code": "word_not_granted", "passed": False}],
                "basis": [], "edits": []})
    if not ok: refused("submission_criteria")
    applied = json.load(open(ap)) if os.path.exists(ap) else {}
    rk = f'{args[3]}|{body.get("agent")}|{body.get("request_id")}'
    if rk in applied:
        answer({"outcome": "already_applied", "action_id": applied[rk], "edits": []})
    if w is not None:
        w["status"] = "used"; json.dump(words, open(wp, "w"))
    applied[rk] = f"act-{len(applied)}"; json.dump(applied, open(ap, "w"))
    answer({"outcome": "applied", "action_id": applied[rk], "edits": []})
refused("invalid_request")
"""

FAKE_ZSTD = r"""#!/usr/bin/env bash
export LC_ALL=C
case "$*" in
  "--version") echo "zstd fake" ;;
  "-q -c") printf 'FAKEZSTD\n'; exec cat ;;
  "-d -q -c") IFS= read -r h; [ "$h" = FAKEZSTD ] || { cat > /dev/null; exit 1; }; exec cat ;;
  *) exit 9 ;;
esac
"""


def write_file(path, text="x\n", mtime=OLD_TS, mode=None):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "w", encoding="utf-8") as f:
        f.write(text)
    os.utime(path, (mtime, mtime))
    if mode is not None:
        os.chmod(path, mode)
    return path


def set_dir_old(path, mtime=OLD_TS):
    for cur, dirs, files in os.walk(path):
        for n in files:
            p = os.path.join(cur, n)
            if not os.path.islink(p):
                os.utime(p, (mtime, mtime))
        for n in dirs:
            p = os.path.join(cur, n)
            if not os.path.islink(p):
                os.utime(p, (mtime, mtime))
    os.utime(path, (mtime, mtime))


class ArchiveEnv:
    def __init__(self, tmp):
        self.tmp = tmp
        self.bin = os.path.join(tmp, "bin")
        self.home = os.path.join(tmp, "home")
        self.proc = os.path.join(tmp, "proc")
        self.state = os.path.join(tmp, "state")
        self.remote = os.path.join(tmp, "remote", "r")
        self.work = os.path.join(tmp, "work")
        self.roots_dir = os.path.join(tmp, "roots")
        self.root_a = os.path.join(self.roots_dir, "a")
        self.private = os.path.join(tmp, "private")
        self.build_lock = os.path.join(tmp, "build.lock")
        for d in (self.bin, self.home, self.proc, self.state, self.remote, self.work, self.root_a, self.private):
            os.makedirs(d, exist_ok=True)
        os.chmod(self.state, 0o700)
        write_file(self.build_lock, "")
        self.rcp = write_file(os.path.join(tmp, "recipient.pub"), "PUBKEY-ONE\n")
        with open(self.rcp, "rb") as f:
            rcp_sha = hashlib.sha256(f.read()).hexdigest()
        self.key = write_file(os.path.join(tmp, "key.asc"), f"KEY {rcp_sha}\n")
        self.cfg = write_file(os.path.join(tmp, "c.json"),
                              json.dumps({"remote": "r:vps-store-backup-enc", "recipient": self.rcp}))
        self.words_path = os.path.join(tmp, "words.json")
        write_file(self.words_path, "[]")
        self.ont_log = os.path.join(tmp, "ont-bodies.log")
        write_file(self.ont_log, "")
        write_file(os.path.join(tmp, "applied.json"), "{}")
        self._install_fakes()
        self._chmods_to_restore = []

    def _install_fakes(self):
        for name, body in (("rclone", FAKE_RCLONE), ("gpg", FAKE_GPG), ("ont", FAKE_ONT),
                           ("gpgconf", "#!/usr/bin/env bash\nexit 0\n")):
            p = write_file(os.path.join(self.bin, name), body, mode=0o755)
            os.chmod(p, 0o755)
        if shutil.which("zstd") is None:
            p = write_file(os.path.join(self.bin, "zstd"), FAKE_ZSTD, mode=0o755)
            os.chmod(p, 0o755)

    def base_env(self, extra=None):
        env = {k: v for k, v in os.environ.items()
               if not k.startswith("GIT_") and not k.startswith("AP_ARCHIVE_")
               and k not in ("ONT_ROLE", "AP_BACKUP_CONFIG", "AP_BUILD_LOCK")}
        env.update({
            "LC_ALL": "C",
            "PATH": f"{self.bin}:{env.get('PATH', '/usr/bin:/bin')}",
            "HOME": self.home,
            "GNUPGHOME": os.path.join(self.tmp, "gnupghome"),
            "FAKE_DIR": self.tmp,
            "AP_BACKUP_CONFIG": self.cfg,
            "AP_ARCHIVE_STATE": self.state,
            "AP_ARCHIVE_ROOTS": self.root_a,
            "AP_ARCHIVE_WORK": self.work,
            "AP_BUILD_LOCK": self.build_lock,
            "AP_ARCHIVE_NOW": NOW_ISO,
            "AP_ARCHIVE_PROC": self.proc,
            "AP_ARCHIVE_PRIVATE": self.private,
        })
        if extra:
            for k, v in extra.items():
                if v is None:
                    env.pop(k, None)
                else:
                    env[k] = v
        return env

    def git(self, args, cwd=None, home=None, check=True):
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        env.update({
            "HOME": home or self.home,
            "GIT_CONFIG_NOSYSTEM": "1",
            "GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@e",
            "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@e",
        })
        p = subprocess.run(["git"] + args, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
        if check and p.returncode != 0:
            raise AssertionError(f"git {args} failed: {p.stderr}")
        return p

    def init_repo(self, path, with_remote=None, branch="main", commit=True):
        os.makedirs(path, exist_ok=True)
        self.git(["init", "-b", branch, path])
        if commit:
            write_file(os.path.join(path, "README"), "hello\n")
            self.git(["add", "README"], cwd=path)
            self.git(["commit", "-m", "init"], cwd=path)
        if with_remote:
            self.git(["init", "--bare", with_remote])
            self.git(["remote", "add", "origin", with_remote], cwd=path)
            if commit:
                self.git(["push", "-u", "origin", branch], cwd=path)
        set_dir_old(path)
        return path

    def make_unreadable(self, path):
        self._chmods_to_restore.append((path, stat.S_IMODE(os.lstat(path).st_mode)))
        os.chmod(path, 0o000)

    def restore_modes(self):
        for path, mode in reversed(self._chmods_to_restore):
            if os.path.lexists(path):
                os.chmod(path, mode)
        self._chmods_to_restore.clear()

    def can_drop_to_nobody(self):
        if os.geteuid() != 0:
            return True
        probe = os.path.join(self.tmp, ".chown-probe")
        write_file(probe, "")
        try:
            os.chown(probe, 65534, 65534)
            return True
        except OSError:
            return False
        finally:
            if os.path.exists(probe):
                os.unlink(probe)

    def _prepare_nobody(self, skip_paths):
        os.chmod(self.tmp, 0o755)
        skip = {os.path.abspath(p) for p in skip_paths}
        for cur, dirs, files in os.walk(self.tmp):
            if os.path.abspath(cur) in skip:
                dirs[:] = []
                continue
            if os.path.abspath(cur) != os.path.abspath(self.tmp):
                os.chown(cur, 65534, 65534)
            for n in list(files):
                p = os.path.join(cur, n)
                if os.path.abspath(p) not in skip and not os.path.islink(p):
                    os.chown(p, 65534, 65534)
        for p in skip:
            if os.path.lexists(p):
                os.chown(p, 0, 0)

    def nobody_tool(self):
        dst = os.path.join(self.tmp, "scripts")
        if not os.path.exists(dst):
            shutil.copytree(os.path.join(REPO, "scripts"), dst, symlinks=True)
        path = os.path.join(dst, "ap-archive")
        os.chmod(dst, 0o755)
        os.chmod(path, 0o755)
        return path

    def run(self, *args, tool=TOOL, extra_env=None, as_nobody=False, skip_chown=()):
        kwargs = {}
        if as_nobody and os.geteuid() == 0:
            if os.path.abspath(tool) == os.path.abspath(TOOL):
                tool = self.nobody_tool()
            self._prepare_nobody(skip_chown)
            kwargs["user"] = 65534
            kwargs["group"] = 65534
        p = subprocess.run(["python3", "-I", "-B", tool] + list(args),
                           env=self.base_env(extra_env), stdin=subprocess.DEVNULL,
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                           timeout=60, **kwargs)
        data = json.loads(p.stdout) if p.stdout.strip().startswith("{") else p.stdout
        return p.returncode, data, p.stderr.strip()

    def add_word(self, key, target):
        with open(self.words_path, encoding="utf-8") as f:
            words = json.load(f)
        words.append({"key": key, "status": "granted", "act_class": "deletion", "target": target})
        write_file(self.words_path, json.dumps(words))

    def upload_and_verify(self, cls, tool=TOOL):
        rc, rec, err = self.run("upload", cls, tool=tool)
        if rc != 0:
            raise AssertionError(f"upload {cls} failed rc={rc} rec={rec} err={err}")
        rid = rec["id"]
        rc, rec, err = self.run("check-restore", rid, "--key-file", self.key, tool=tool)
        if rc != 0:
            raise AssertionError(f"check-restore {rid} failed rc={rc} rec={rec} err={err}")
        return rid

    def prune_record(self, rid, cls="session-records", verb="prune", extra_env=None, as_nobody=False, skip_chown=()):
        wkey = f"w-{rid[-12:]}"
        self.add_word(wkey, f"ap-archive:{cls}:{rid}")
        return self.run(verb, rid, "--owner-word", wkey, "--client", "cli", "--agent", "ag", "--session", "s1",
                        extra_env=extra_env, as_nobody=as_nobody, skip_chown=skip_chown)

    def read_manifest(self, rid):
        with open(os.path.join(self.state, f"{rid}.manifest.gz"), "rb") as f:
            return gzip.decompress(f.read())

    def write_planned_rebuildable(self, dirs):
        rows = []
        for d in dirs:
            for cur, _, files in os.walk(d):
                for n in files:
                    p = os.path.join(cur, n)
                    if not os.path.islink(p):
                        st = os.lstat(p)
                        rows.append({"path": p.lstrip("/"), "size": st.st_size, "mtime_ns": st.st_mtime_ns, "sha256": ""})
        rows.sort(key=lambda r: r["path"])
        manifest = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        sha = hashlib.sha256(manifest).hexdigest()
        rid = f"rebuildable-older-3d-20261211T140000Z-{sha[:8]}"
        with open(os.path.join(self.state, f"{rid}.manifest.gz"), "wb") as f:
            f.write(gzip.compress(manifest, mtime=0))
        cutoff = (datetime.datetime(2026, 12, 8, 14, 0, tzinfo=datetime.timezone.utc)).strftime("%Y-%m-%dT%H:%M:%SZ")
        rec = {"id": rid, "class": "rebuildable", "cutoff": cutoff, "work_root": self.work,
               "dirs": [d.lstrip("/") for d in dirs], "count": len(dirs), "files": len(rows),
               "bytes": sum(r["size"] for r in rows), "links_skipped": 0, "unresolved_holds": [],
               "sha256": sha, "state": "planned"}
        with open(os.path.join(self.state, "log.jsonl"), "a") as f:
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        return rid

    def make_session(self, project, sid, jsonl_lines, extra_files=None):
        pdir = os.path.join(self.root_a, "projects", project)
        jpath = write_file(os.path.join(pdir, f"{sid}.jsonl"),
                           "".join((ln if isinstance(ln, str) else json.dumps(ln)) + "\n" for ln in jsonl_lines))
        for rel_p, body in (extra_files or {}).items():
            write_file(os.path.join(pdir, sid, rel_p), body)
        return jpath

    def ont_bodies(self):
        if not os.path.exists(self.ont_log):
            return []
        with open(self.ont_log, encoding="utf-8") as f:
            return [json.loads(line) for line in f]


class BaseCase(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-keeps-")
        self.e = ArchiveEnv(self._td.name)

    def tearDown(self):
        self.e.restore_modes()
        self._td.cleanup()

    def neutral_cwd(self, name="neutral-cwd"):
        d = os.path.join(self.e.tmp, name)
        os.makedirs(d, exist_ok=True)
        return d


class TestNames(BaseCase):
    def test_word_in_task_dir_name(self):
        for w in PROTECTED_WORDS:
            for variant in (w.lower(), w.upper()):
                with self.subTest(word=variant):
                    td = tempfile.TemporaryDirectory(prefix="ap-keeps-n-")
                    try:
                        e = ArchiveEnv(td.name)
                        f = write_file(os.path.join(e.work, f"ws-{variant}_2", "a.txt"))
                        rid = e.upload_and_verify("task-dirs")
                        rc, _, err = e.prune_record(rid, cls="task-dirs")
                        self.assertEqual(rc, 0, err)
                        self.assertTrue(os.path.exists(f), f"deleted {f}")
                    finally:
                        td.cleanup()

    def test_word_in_deep_directory_name(self):
        for w in PROTECTED_WORDS:
            for variant in (w.lower(), w.upper()):
                with self.subTest(word=variant):
                    td = tempfile.TemporaryDirectory(prefix="ap-keeps-n-")
                    try:
                        e = ArchiveEnv(td.name)
                        keep = write_file(os.path.join(e.work, "ws-clean", "keep.txt"))
                        write_file(os.path.join(e.work, "ws-clean", "a", "b", "c", variant, "f.txt"))
                        rid = e.upload_and_verify("task-dirs")
                        rc, _, err = e.prune_record(rid, cls="task-dirs")
                        self.assertEqual(rc, 0, err)
                        self.assertTrue(os.path.exists(keep), f"deleted {keep}")
                    finally:
                        td.cleanup()

    def test_word_in_file_name(self):
        for w in PROTECTED_WORDS:
            for variant in (w.lower(), w.upper()):
                with self.subTest(word=variant):
                    td = tempfile.TemporaryDirectory(prefix="ap-keeps-n-")
                    try:
                        e = ArchiveEnv(td.name)
                        keep = write_file(os.path.join(e.work, "ws-clean", "keep.txt"))
                        write_file(os.path.join(e.work, "ws-clean", "docs", f"item_{variant}.txt"))
                        rid = e.upload_and_verify("task-dirs")
                        rc, _, err = e.prune_record(rid, cls="task-dirs")
                        self.assertEqual(rc, 0, err)
                        self.assertTrue(os.path.exists(keep), f"deleted {keep}")
                    finally:
                        td.cleanup()

    def test_word_in_claude_project_name(self):
        cwd = self.neutral_cwd()
        for w in PROTECTED_WORDS:
            for variant in (w.lower(), w.upper()):
                with self.subTest(word=variant):
                    td = tempfile.TemporaryDirectory(prefix="ap-keeps-n-")
                    try:
                        e = ArchiveEnv(td.name)
                        j = e.make_session(f"-root-workspace-work-{variant}-proj", "s1", [{"cwd": cwd}])
                        rid = e.upload_and_verify("session-records")
                        rc, _, err = e.prune_record(rid)
                        self.assertEqual(rc, 0, err)
                        self.assertTrue(os.path.exists(j), f"deleted {j}")
                    finally:
                        td.cleanup()

    def test_near_misses_not_protected_task_dir(self):
        paths = [write_file(os.path.join(self.e.work, n, "a.txt"))
                 for n in ("ws-reduce", "telephone", "macademia")]
        rid = self.e.upload_and_verify("task-dirs")
        rc, _, err = self.e.prune_record(rid, cls="task-dirs")
        self.assertEqual(rc, 0, err)
        for p in paths:
            self.assertFalse(os.path.exists(p), f"should delete {p}")

    def test_near_misses_not_protected_session(self):
        cwd = self.neutral_cwd()
        paths = [self.e.make_session(f"-root-workspace-{n}", f"s{i}", [{"cwd": cwd}])
                 for i, n in enumerate(("ws-reduce", "telephone", "macademia"))]
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        for p in paths:
            self.assertFalse(os.path.exists(p), f"should delete {p}")

    def test_private_root_task_dir_and_below(self):
        f_eq = write_file(os.path.join(self.e.work, "privroot", "a.txt"))
        f_sub = write_file(os.path.join(self.e.work, "privroot", "sub", "b.txt"))
        rid = self.e.upload_and_verify("task-dirs")
        rc, _, err = self.e.prune_record(rid, cls="task-dirs",
                                         extra_env={"AP_ARCHIVE_PRIVATE": os.path.join(self.e.work, "privroot")})
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f_eq))
        self.assertTrue(os.path.exists(f_sub))

    def test_private_root_session_cwd_and_below(self):
        sub = os.path.join(self.e.private, "sub")
        os.makedirs(sub, exist_ok=True)
        j1 = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": self.e.private}])
        j2 = self.e.make_session("-root-workspace-neutral", "s2", [{"cwd": sub}])
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j1))
        self.assertTrue(os.path.exists(j2))

    def test_private_root_sibling_prefix_not_protected(self):
        sib = self.e.private + "2"
        os.makedirs(sib, exist_ok=True)
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": sib}])
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j))


class TestRepositories(BaseCase):
    def _assert_task_dir_kept(self, keep_path, as_nobody=False, skip_chown=()):
        rid = self.e.upload_and_verify("task-dirs")
        rc, _, err = self.e.prune_record(rid, cls="task-dirs", as_nobody=as_nobody, skip_chown=skip_chown)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(keep_path), f"deleted {keep_path}")

    def test_clean_pushed_clone_kept(self):
        rem = os.path.join(self.e.tmp, "rem.git")
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-clone"), with_remote=rem)
        self._assert_task_dir_kept(os.path.join(repo, "README"))

    def test_clean_linked_worktree_kept(self):
        main = self.e.init_repo(os.path.join(self.e.tmp, "main"), with_remote=os.path.join(self.e.tmp, "rem.git"))
        wt = os.path.join(self.e.work, "ws-wt")
        self.e.git(["worktree", "add", "-b", "br", wt], cwd=main)
        self.e.git(["push", "-u", "origin", "br"], cwd=wt)
        set_dir_old(wt)
        self._assert_task_dir_kept(os.path.join(wt, "README"))

    def test_submodule_with_unpushed_branch_kept(self):
        keep = write_file(os.path.join(self.e.work, "ws-sub", "keep.txt"))
        rid = self.e.upload_and_verify("task-dirs")
        src = self.e.init_repo(os.path.join(self.e.tmp, "subsrc"), with_remote=os.path.join(self.e.tmp, "srem.git"))
        self.e.git(["checkout", "-b", "unpushed"], cwd=src)
        write_file(os.path.join(src, "u.txt"), "unpushed\n")
        self.e.git(["add", "u.txt"], cwd=src)
        self.e.git(["commit", "-m", "unpushed"], cwd=src)
        outer = self.e.init_repo(os.path.join(self.e.work, "ws-sub", "outer"))
        self.e.git(["-c", "protocol.file.allow=always", "submodule", "add", src, "sub"], cwd=outer)
        rc, _, err = self.e.prune_record(rid, cls="task-dirs")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(keep))

    def test_bare_repo_dot_git_name_kept(self):
        td = os.path.join(self.e.work, "ws-bare-ext")
        keep = write_file(os.path.join(td, "keep.txt"))
        self.e.git(["init", "--bare", os.path.join(td, "x.git")])
        set_dir_old(td)
        self._assert_task_dir_kept(keep)

    def test_bare_repo_plain_name_kept(self):
        td = os.path.join(self.e.work, "ws-bare-plain")
        keep = write_file(os.path.join(td, "keep.txt"))
        self.e.git(["init", "--bare", os.path.join(td, "plain")])
        set_dir_old(td)
        self._assert_task_dir_kept(keep)

    def test_dot_git_symlink_kept(self):
        main = self.e.init_repo(os.path.join(self.e.tmp, "main"), with_remote=os.path.join(self.e.tmp, "rem.git"))
        td = os.path.join(self.e.work, "ws-link")
        keep = write_file(os.path.join(td, "README"), "hello\n")
        os.symlink(os.path.join(main, ".git"), os.path.join(td, ".git"))
        set_dir_old(td)
        self._assert_task_dir_kept(keep)

    def test_repo_four_levels_deep_kept(self):
        td = os.path.join(self.e.work, "ws-deep")
        keep = write_file(os.path.join(td, "keep.txt"))
        self.e.init_repo(os.path.join(td, "a", "b", "c", "d"), with_remote=os.path.join(self.e.tmp, "rem.git"))
        set_dir_old(td)
        self._assert_task_dir_kept(keep)

    def test_repo_created_between_upload_and_prune_kept(self):
        td = os.path.join(self.e.work, "ws-late")
        keep = write_file(os.path.join(td, "keep.txt"))
        rid = self.e.upload_and_verify("task-dirs")
        self.e.init_repo(os.path.join(td, "repo"), with_remote=os.path.join(self.e.tmp, "rem.git"))
        rc, _, err = self.e.prune_record(rid, cls="task-dirs")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(keep))

    def test_unreadable_part_kept(self):
        if not self.e.can_drop_to_nobody():
            self.skipTest("running as root without uid 65534 mapped; cannot make path unreadable")
        td = os.path.join(self.e.work, "ws-unr")
        keep = write_file(os.path.join(td, "keep.txt"))
        rid = self.e.upload_and_verify("task-dirs")
        locked = os.path.join(td, "locked")
        os.makedirs(locked)
        self.e.make_unreadable(locked)
        rc, _, err = self.e.prune_record(rid, cls="task-dirs", as_nobody=True, skip_chown=(locked,))
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(keep))


class TestSessionRecords(BaseCase):
    def _prune_session(self, lines, extra_files=None, project="-root-workspace-neutral",
                       as_nobody=False, skip_chown=()):
        j = self.e.make_session(project, "s1", lines, extra_files=extra_files)
        rid = self.e.upload_and_verify("session-records")
        if skip_chown:
            for p in skip_chown:
                self.e.make_unreadable(p)
        rc, rec, err = self.e.prune_record(rid, as_nobody=as_nobody, skip_chown=skip_chown)
        self.assertEqual(rc, 0, err)
        return j, rec

    def test_good_neutral_session_deleted(self):
        j, _ = self._prune_session([{"cwd": self.neutral_cwd()}])
        self.assertFalse(os.path.exists(j))

    def test_no_cwd_kept(self):
        j, _ = self._prune_session([{"msg": "no cwd here"}])
        self.assertTrue(os.path.exists(j))

    def test_two_cwds_one_protected_kept(self):
        prot = os.path.join(self.e.tmp, "edu-proj")
        os.makedirs(prot)
        j, _ = self._prune_session([{"cwd": self.neutral_cwd()}, {"cwd": prot}])
        self.assertTrue(os.path.exists(j))

    def test_nested_cwd_kept(self):
        prot = os.path.join(self.e.tmp, "phone-app")
        os.makedirs(prot)
        j, _ = self._prune_session([{"cwd": self.neutral_cwd()}, {"a": {"b": [{"cwd": prot}]}}])
        self.assertTrue(os.path.exists(j))

    def test_broken_json_line_kept(self):
        j, _ = self._prune_session([{"cwd": self.neutral_cwd()}, "{not json"])
        self.assertTrue(os.path.exists(j))

    def test_unreadable_jsonl_file_kept(self):
        if not self.e.can_drop_to_nobody():
            self.skipTest("running as root without uid 65534 mapped; cannot make file unreadable")
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": self.neutral_cwd()}],
                                extra_files={"subagents/u.jsonl": json.dumps({"cwd": self.neutral_cwd()}) + "\n"})
        rid = self.e.upload_and_verify("session-records")
        sub = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1", "subagents", "u.jsonl")
        self.e.make_unreadable(sub)
        rc, _, err = self.e.prune_record(rid, as_nobody=True, skip_chown=(sub,))
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j))

    def test_relative_cwd_kept(self):
        j, _ = self._prune_session([{"cwd": "relative/path"}])
        self.assertTrue(os.path.exists(j))

    def test_missing_cwd_dir_neutral_deleted(self):
        j, _ = self._prune_session([{"cwd": os.path.join(self.e.tmp, "does-not-exist")}])
        self.assertFalse(os.path.exists(j))

    def test_cwd_is_file_not_dir_kept(self):
        f = write_file(os.path.join(self.e.tmp, "afile.txt"))
        j, _ = self._prune_session([{"cwd": f}])
        self.assertTrue(os.path.exists(j))

    def test_cwd_symlink_to_protected_dir_kept(self):
        target = os.path.join(self.e.tmp, "edu-real")
        os.makedirs(target)
        link = os.path.join(self.e.tmp, "neutral-link")
        os.symlink(target, link)
        j, _ = self._prune_session([{"cwd": link}])
        self.assertTrue(os.path.exists(j))

    def test_cwd_in_neutral_worktree_of_edu_repo_kept(self):
        main = self.e.init_repo(os.path.join(self.e.tmp, "edu-x", "main"))
        wt = os.path.join(self.e.tmp, "neutral-wt")
        self.e.git(["worktree", "add", "-b", "br", wt], cwd=main)
        j, _ = self._prune_session([{"cwd": wt}])
        self.assertTrue(os.path.exists(j))

    def test_subagent_jsonl_with_protected_cwd_keeps_whole_session(self):
        prot = os.path.join(self.e.tmp, "academy-dir")
        os.makedirs(prot)
        sub_txt = json.dumps({"cwd": prot}) + "\n"
        j, _ = self._prune_session([{"cwd": self.neutral_cwd()}],
                                   extra_files={"subagents/agent-1.jsonl": sub_txt})
        sub_p = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1", "subagents", "agent-1.jsonl")
        self.assertTrue(os.path.exists(j))
        self.assertTrue(os.path.exists(sub_p))


class TestProtectedRepository(BaseCase):
    def _prune_in_repo(self, repo, extra_env=None):
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": repo}])
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid, extra_env=extra_env)
        self.assertEqual(rc, 0, err)
        return j

    def test_remote_url_protected_word_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        self.e.git(["remote", "add", "origin", "https://example.com/edu-repo.git"], cwd=repo)
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_include_path_protected_word_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        inc = write_file(os.path.join(self.e.tmp, "extra.cfg"),
                         '[remote "origin"]\n\turl = https://example.com/academy.git\n')
        self.e.git(["config", "--local", "include.path", inc], cwd=repo)
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_backslash_continued_line_protected_word_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        cfg = os.path.join(repo, ".git", "config")
        with open(cfg, "a", encoding="utf-8") as f:
            f.write('[remote "origin"]\n\turl = https://example.com/ed\\\nu-repo.git\n')
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_config_worktree_protected_word_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        self.e.git(["config", "--local", "extensions.worktreeConfig", "true"], cwd=repo)
        write_file(os.path.join(repo, ".git", "config.worktree"),
                   '[remote "origin"]\n\turl = https://example.com/phone-app.git\n')
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_url_insteadof_protected_word_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        with open(os.path.join(repo, ".git", "config"), "a") as f:
            f.write('[url "https://example.com/acad/"]\n\tinsteadOf = short:\n')
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_config_key_protected_word_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        with open(os.path.join(repo, ".git", "config"), "a") as f:
            f.write("[education]\n\tflag = true\n")
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_git_dir_env_pointing_to_neutral_repo_still_keeps(self):
        neutral = self.e.init_repo(os.path.join(self.e.tmp, "other-neutral"))
        prot = self.e.init_repo(os.path.join(self.e.tmp, "target-r"))
        self.e.git(["remote", "add", "origin", "https://example.com/edu-repo.git"], cwd=prot)
        j = self._prune_in_repo(prot, extra_env={"GIT_DIR": os.path.join(neutral, ".git")})
        self.assertTrue(os.path.exists(j))

    def test_damaged_repository_kept(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "broken-r"))
        write_file(os.path.join(repo, ".git", "config"), "[broken\n")
        self.assertTrue(os.path.exists(self._prune_in_repo(repo)))

    def test_global_config_only_does_not_protect(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-r"))
        write_file(os.path.join(self.e.home, ".gitconfig"),
                   '[user]\n\tname = academy\n[url "https://example.com/edu/"]\n\tinsteadOf = e:\n')
        self.assertFalse(os.path.exists(self._prune_in_repo(repo)))


class TestBuildOutput(BaseCase):
    def test_outside_git_rejected_at_plan_and_prune(self):
        d = os.path.join(self.e.work, "ws-out", "target")
        f = write_file(os.path.join(d, "a.out"))
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(d.lstrip("/"), plan.get("dirs", []))
        rid = self.e.write_planned_rebuildable([d])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f))

    def test_ignored_by_repo_above_work_root_rejected(self):
        self.e.init_repo(self.e.tmp)
        write_file(os.path.join(self.e.tmp, ".gitignore"), "target/\n")
        d = os.path.join(self.e.work, "ws-above", "target")
        f = write_file(os.path.join(d, "a.out"))
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(d.lstrip("/"), plan.get("dirs", []))
        rid = self.e.write_planned_rebuildable([d])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f))

    def test_tracked_in_part_rejected_at_plan_and_prune(self):
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-trk"))
        write_file(os.path.join(repo, ".gitignore"), "target/ignored.out\n")
        d = os.path.join(repo, "target")
        t = write_file(os.path.join(d, "tracked.out"))
        write_file(os.path.join(d, "ignored.out"))
        rid = self.e.write_planned_rebuildable([d])
        self.e.git(["add", "target/tracked.out"], cwd=repo)
        self.e.git(["commit", "-m", "track"], cwd=repo)
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(d.lstrip("/"), plan.get("dirs", []))
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(t))

    def test_in_worktree_of_protected_repo_rejected(self):
        main = self.e.init_repo(os.path.join(self.e.tmp, "edu-main"))
        wt = os.path.join(self.e.work, "ws-wt")
        self.e.git(["worktree", "add", "-b", "br", wt], cwd=main)
        write_file(os.path.join(wt, ".gitignore"), "target/\n")
        d = os.path.join(wt, "target")
        f = write_file(os.path.join(d, "a.out"))
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(d.lstrip("/"), plan.get("dirs", []))
        rid = self.e.write_planned_rebuildable([d])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f))

    def test_protected_path_rejected(self):
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-Edu"))
        write_file(os.path.join(repo, ".gitignore"), "target/\n")
        d = os.path.join(repo, "target")
        f = write_file(os.path.join(d, "a.out"))
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(d.lstrip("/"), plan.get("dirs", []))
        rid = self.e.write_planned_rebuildable([d])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f))

    def test_good_ignored_in_task_dir_repo_goes(self):
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-clean"))
        write_file(os.path.join(repo, ".gitignore"), "target/\n")
        d = os.path.join(repo, "target")
        f = write_file(os.path.join(d, "a.out"))
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertEqual(plan.get("dirs"), [d.lstrip("/")])
        rc, _, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(f))


class TestUploadsUnchanged(BaseCase):
    def _origin_main_tool(self):
        p = subprocess.run(["git", "-C", REPO, "show", "origin/main:scripts/ap-archive"],
                           stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        if p.returncode != 0:
            self.skipTest("origin/main:scripts/ap-archive cannot be read")
        path = os.path.join(self.e.tmp, "origin-ap-archive")
        with open(path, "wb") as f:
            f.write(p.stdout)
        os.chmod(path, 0o755)
        return path

    def _populate_combined_tree(self):
        cwd = self.neutral_cwd()
        self.e.make_session("-root-workspace-neutral", "s-ok", [{"cwd": cwd}])
        self.e.make_session("-root-workspace-work-edu-lessons", "s-edu", [{"cwd": cwd}])
        self.e.make_session("-root-workspace-neutral", "s-nocwd", [{"msg": "x"}])
        self.e.make_session("-root-workspace-neutral", "s-bad", [{"cwd": cwd}, "{bad"])
        self.e.make_session("-root-workspace-neutral", "s-rel", [{"cwd": "rel"}])
        self.e.make_session("-root-workspace-neutral", "s-gone", [{"cwd": os.path.join(self.e.tmp, "gone")}])
        self.e.make_session("-root-workspace-neutral", "s-sub", [{"cwd": cwd}],
                            extra_files={"subagents/a.jsonl": json.dumps({"cwd": os.path.join(self.e.tmp, "edu-d")}) + "\n"})
        write_file(os.path.join(self.e.work, "ws-clean", "a.txt"))
        write_file(os.path.join(self.e.work, "ws-Edu_2", "b.txt"))
        write_file(os.path.join(self.e.work, "ws-deep", "a", "b", "phone", "c.txt"))
        self.e.init_repo(os.path.join(self.e.work, "ws-clone"), with_remote=os.path.join(self.e.tmp, "rem.git"))
        self.e.git(["init", "--bare", os.path.join(self.e.work, "ws-bare", "x.git")])
        set_dir_old(os.path.join(self.e.work, "ws-bare"))

    def test_plan_and_upload_match_origin_main(self):
        orig = self._origin_main_tool()
        self._populate_combined_tree()
        for cls in ("session-records", "task-dirs"):
            rc1, p1, e1 = self.e.run("plan", cls, tool=TOOL)
            rc2, p2, e2 = self.e.run("plan", cls, tool=orig)
            self.assertEqual((rc1, p1, e1), (rc2, p2, e2), f"plan {cls} differs")
            st1, st2 = os.path.join(self.e.tmp, f"st1-{cls}"), os.path.join(self.e.tmp, f"st2-{cls}")
            for d in (st1, st2):
                os.makedirs(d); os.chmod(d, 0o700)
            cfg1 = write_file(os.path.join(self.e.tmp, f"c1-{cls}.json"), json.dumps({"remote": f"r1{cls}:x", "recipient": self.e.rcp}))
            cfg2 = write_file(os.path.join(self.e.tmp, f"c2-{cls}.json"), json.dumps({"remote": f"r2{cls}:x", "recipient": self.e.rcp}))
            os.makedirs(os.path.join(self.e.tmp, "remote", f"r1{cls}"))
            os.makedirs(os.path.join(self.e.tmp, "remote", f"r2{cls}"))
            rc1, u1, e1 = self.e.run("upload", cls, tool=TOOL, extra_env={"AP_ARCHIVE_STATE": st1, "AP_BACKUP_CONFIG": cfg1})
            rc2, u2, e2 = self.e.run("upload", cls, tool=orig, extra_env={"AP_ARCHIVE_STATE": st2, "AP_BACKUP_CONFIG": cfg2})
            self.assertEqual((rc1, rc2), (0, 0), f"upload {cls}: {e1} / {e2}")
            with open(os.path.join(st1, f"{u1['id']}.manifest.gz"), "rb") as f:
                m1 = gzip.decompress(f.read())
            with open(os.path.join(st2, f"{u2['id']}.manifest.gz"), "rb") as f:
                m2 = gzip.decompress(f.read())
            self.assertEqual(m1, m2, f"manifest {cls} differs")
            self.assertEqual(u1["sha256"], u2["sha256"])


class TestCountsAndStoreParams(BaseCase):
    def test_session_records_counts_and_neighbor_deleted(self):
        j_prot = self.e.make_session("-root-workspace-neutral", "sp", [{"msg": "no cwd"}],
                                     extra_files={"gone.txt": "gone\n"})
        j_ok = self.e.make_session("-root-workspace-neutral", "sn", [{"cwd": self.neutral_cwd()}])
        ok_size = os.path.getsize(j_ok)
        rid = self.e.upload_and_verify("session-records")
        os.unlink(os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "sp", "gone.txt"))
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j_prot))
        self.assertFalse(os.path.exists(j_ok))
        self.assertEqual(rec.get("kept_protected"), 1)
        self.assertEqual(rec.get("already_absent"), 1)
        self.assertEqual(rec.get("deleted"), 1)
        self.assertEqual(rec.get("bytes_freed"), ok_size)

    def test_task_dirs_counts_and_neighbor_deleted(self):
        f_prot = write_file(os.path.join(self.e.work, "ws-edu", "keep.txt"), "keep\n")
        f_gone = write_file(os.path.join(self.e.work, "ws-edu", "gone.txt"), "gone\n")
        f_ok = write_file(os.path.join(self.e.work, "ws-clean", "ok.txt"), "ok\n")
        rid = self.e.upload_and_verify("task-dirs")
        os.unlink(f_gone)
        rc, rec, err = self.e.prune_record(rid, cls="task-dirs")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f_prot))
        self.assertFalse(os.path.exists(f_ok))
        self.assertEqual(rec.get("kept_protected"), 1)
        self.assertEqual(rec.get("already_absent"), 1)
        self.assertEqual(rec.get("deleted"), 1)
        self.assertEqual(rec.get("bytes_freed"), 3)

    def test_rebuildable_counts_and_neighbor_deleted(self):
        d_out = os.path.join(self.e.work, "ws-out", "target")
        f_prot = write_file(os.path.join(d_out, "keep.out"), "keep\n")
        f_gone = write_file(os.path.join(d_out, "gone.out"), "gone\n")
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-clean"))
        write_file(os.path.join(repo, ".gitignore"), "target/\n")
        d_ok = os.path.join(repo, "target")
        f_ok = write_file(os.path.join(d_ok, "ok.out"), "ok\n")
        rid = self.e.write_planned_rebuildable([d_out, d_ok])
        os.unlink(f_gone)
        rc, rec, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f_prot))
        self.assertFalse(os.path.exists(f_ok))
        self.assertEqual(rec.get("kept_protected"), 1)
        self.assertEqual(rec.get("already_absent"), 1)
        self.assertEqual(rec.get("deleted"), 1)
        self.assertEqual(rec.get("bytes_freed"), 3)

    def test_store_action_work56_closed_parameters(self):
        self.e.make_session("-root-workspace-neutral", "sp", [{"msg": "no cwd"}])
        self.e.make_session("-root-workspace-neutral", "sn", [{"cwd": self.neutral_cwd()}])
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid, extra_env={"AP_ARCHIVE_WORK56": "1", "FAKE_SCHEMA_VER": "56"})
        self.assertEqual(rc, 0, err)
        seen = {}
        for entry in self.e.ont_bodies():
            b = entry["body"]
            at = b.get("action_type")
            if at in ("prune_offload_archive", "close_offload_archive"):
                seen.setdefault(at, []).append(set(b["parameters"].keys()))
        self.assertIn("prune_offload_archive", seen)
        self.assertIn("close_offload_archive", seen)
        for keys in seen["prune_offload_archive"]:
            self.assertNotIn("kept_protected", keys)
            self.assertLessEqual(keys, PRUNE_56_KEYS)
        for keys in seen["close_offload_archive"]:
            self.assertNotIn("kept_protected", keys)
            self.assertLessEqual(keys, CLOSE_56_KEYS)


if __name__ == "__main__":
    unittest.main()
