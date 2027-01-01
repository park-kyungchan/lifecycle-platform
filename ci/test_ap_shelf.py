"""Tests for scripts/ap-shelf (first part: plan).

Synthetic filesystem tree only; no real session contents, names, or paths.
"""
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import sqlite3
import subprocess
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "scripts" / "ap-shelf"
TABLE = REPO / "scripts" / "ap-shelf.json"

DAY_S = 86400
DAY_NS = DAY_S * 1_000_000_000


def _load_shelf():
    loader = importlib.machinery.SourceFileLoader("ap_shelf_mod", str(SCRIPT))
    spec = importlib.util.spec_from_loader("ap_shelf_mod", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _make_fake_ont(bin_dir, intents=None, holds=None, units=None, fail=False):
    """Write a synthetic `ont` executable returning canned search/get JSON."""
    payload = {
        "intents": intents or [],
        "holds": holds or [],
        "units": units or [],
        "fail": fail,
    }
    data_path = bin_dir / "ont-data.json"
    data_path.write_text(json.dumps(payload), encoding="utf-8")
    ont_path = bin_dir / "ont"
    ont_path.write_text(
        f"""#!/usr/bin/env python3
import json, sys
data = json.load(open({str(data_path)!r}))
if data["fail"]:
    print(json.dumps({{"status": "refused", "code": "store_down"}}))
    sys.exit(0)
req = json.loads(sys.stdin.read() or "{{}}")
cmd = sys.argv[1] if len(sys.argv) > 1 else ""
if cmd == "search":
    ot = req.get("object_type")
    key = {{"intent": "intents", "hold": "holds", "unit": "units"}}.get(ot)
    objs = data.get(key, []) if key else []
    print(json.dumps({{"status": "ok", "result": {{"basis": {{"qualified": True}}, "objects": objs, "continuation": None}}}}))
elif cmd == "get":
    uid = req.get("id", {{}}).get("native_key")
    objs = [u for u in data.get("units", []) if u.get("id", {{}}).get("native_key") == uid]
    print(json.dumps({{"status": "ok", "result": {{"objects": objs}}}}))
else:
    print(json.dumps({{"status": "refused", "code": "bad_cmd"}}))
""",
        encoding="utf-8",
    )
    os.chmod(ont_path, 0o755)


def _obj(otype, key, fields):
    return {
        "id": {"object_type": otype, "native_key": key},
        "head": {"fields": {k: {"kind": "value", "value": v} for k, v in fields.items()}},
    }


def _make_git_repo(repo_dir, remote_url="https://example.invalid/org/clean-repo.git",
                   dirty=False, stash=False, unpushed=False, linked_wt=None, bare_parent=None):
    """Create a synthetic git repository with an optional remote bare repo."""
    repo_dir.mkdir(parents=True, exist_ok=True)
    env = dict(os.environ)
    env.update({
        "GIT_AUTHOR_NAME": "Tester",
        "GIT_AUTHOR_EMAIL": "t@example.invalid",
        "GIT_COMMITTER_NAME": "Tester",
        "GIT_COMMITTER_EMAIL": "t@example.invalid",
        "LC_ALL": "C",
    })
    if bare_parent is None:
        bare_dir = repo_dir.parent / (repo_dir.name + ".remote.git")
    else:
        bare_dir = bare_parent
    subprocess.run(["git", "init", "--bare", "-b", "main", str(bare_dir)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    subprocess.run(["git", "init", "-b", "main", str(repo_dir)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    subprocess.run(["git", "-C", str(repo_dir), "remote", "add", "origin", str(bare_dir)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    (repo_dir / "README.txt").write_text("hello\n", encoding="utf-8")
    subprocess.run(["git", "-C", str(repo_dir), "add", "README.txt"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    subprocess.run(["git", "-C", str(repo_dir), "commit", "-m", "init"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    subprocess.run(["git", "-C", str(repo_dir), "push", "-u", "origin", "main"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    if remote_url != str(bare_dir):
        subprocess.run(["git", "-C", str(repo_dir), "remote", "set-url", "origin", remote_url], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    if unpushed:
        (repo_dir / "extra.txt").write_text("local only\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo_dir), "add", "extra.txt"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
        subprocess.run(["git", "-C", str(repo_dir), "commit", "-m", "unpushed"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    if stash:
        (repo_dir / "README.txt").write_text("stashed change\n", encoding="utf-8")
        subprocess.run(["git", "-C", str(repo_dir), "stash", "push", "-m", "wip"], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)
    if dirty:
        (repo_dir / "dirty.txt").write_text("untracked\n", encoding="utf-8")
    if linked_wt is not None:
        subprocess.run(["git", "-C", str(repo_dir), "worktree", "add", "-b", "wt-branch", str(linked_wt)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, env=env)


def _make_agy_db(db_path, workspace_uri):
    db_path.parent.mkdir(parents=True, exist_ok=True)
    uri_bytes = workspace_uri.encode("utf-8")
    blob = bytes([len(uri_bytes)]) + uri_bytes
    conn = sqlite3.connect(str(db_path))
    try:
        conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
        conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (blob,))
        conn.commit()
    finally:
        conn.close()


def _snapshot_tree(root):
    snap = {}
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        for name in [None] + sorted(dirnames) + sorted(filenames):
            p = dirpath if name is None else os.path.join(dirpath, name)
            st = os.lstat(p)
            rel = os.path.relpath(p, root)
            snap[rel] = (st.st_mode, st.st_size, st.st_mtime_ns, st.st_ctime_ns)
    return snap


class TestApShelfPlan(unittest.TestCase):
    def setUp(self):
        self.shelf = _load_shelf()
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-shelf-test-"))
        self.root = self.tmp / "root"
        self.bin_dir = self.tmp / "bin"
        self.bin_dir.mkdir(parents=True)
        # Standard host layout under AP_SHELF_ROOT
        for rel in (
            "proc",
            "etc/systemd/system",
            "etc/cron.d",
            "etc/agent-platform",
            "usr/local/bin",
            "root/.local/bin",
            "root/.claude/projects",
            "root/.codex/sessions",
            "root/.agy-accounts",
            "root/.gemini/antigravity-cli",
            "root/workspace/work",
            "root/workspace/archive",
            "var/lib/agent-platform/archive",
            "var/lib/agent-platform/evals/intake",
            "var/lib/agent-platform/units",
            "var/lib/agent-platform/reviews",
            "var/lib/agent-platform/corpus-releases",
            "var/lib/agent-platform/pg/dumps",
        ):
            (self.root / rel).mkdir(parents=True, exist_ok=True)
        held_file = self.root / "var/lib/agent-platform/archive/held-paths.json"
        held_file.write_text(json.dumps({"schema_version": 1, "held": []}), encoding="utf-8")
        os.chmod(held_file, 0o644)
        wt_file = self.root / "etc/agent-platform/protected-worktrees.json"
        wt_file.write_text(json.dumps({"paths": []}), encoding="utf-8")
        os.chmod(wt_file, 0o644)
        _make_fake_ont(self.bin_dir)
        self.old_env = os.environ.copy()
        os.environ["AP_SHELF_ROOT"] = str(self.root)
        os.environ["PATH"] = f"{self.bin_dir}:{self.old_env.get('PATH', '')}"
        # Advance synthetic clock 29 days past creation so fresh synthetic dirs count as old, and as younger than `protected_days`
        # (at 30 the outcome would hang on the few milliseconds by which a file's ctime lags behind the clock)
        self.future_now_ns = time.time_ns() + 29 * DAY_NS

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old_env)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _table_with_thirty(self):
        rows = self.shelf.load_table(str(TABLE))
        for r in rows:
            if "protected_days" in r:
                r["protected_days"] = 30
        return rows

    def _plan(self, row=None, now_ns=None):
        rows = self._table_with_thirty()
        _, results = self.shelf.run_plan(rows, row_filter=row, now_ns=self.future_now_ns if now_ns is None else now_ns)
        return results

    def _by_name(self, results, name):
        matches = [r for r in results if any(os.path.basename(p) == name for p in r["paths"])]
        self.assertEqual(len(matches), 1, f"expected 1 match for {name}, got {matches}")
        return matches[0]

    def _make_work(self, name):
        d = self.root / "root/workspace/work" / name
        d.mkdir(parents=True, exist_ok=True)
        f = d / "notes.txt"
        f.write_text("clean data\n", encoding="utf-8")
        return d, f

    # spec: specs/ap/shelf.md#R1
    def test_table_shape(self):
        rows = self.shelf.load_table(str(TABLE))
        self.assertEqual(
            [(r["name"], r["units"], r["idle_days"]) for r in rows],
            [("helium", "helium", 1), ("claude", "claude", 3), ("runs", "runs", 7), ("work", "work", 7), ("dumps", "dumps", 2)],
        )

    # spec: specs/ap/shelf.md#R3
    def test_gate1_path_symlink_and_clean(self):
        real_d, _ = self._make_work("real-dir")
        link_d = self.root / "root/workspace/work/link-dir"
        os.symlink(str(real_d), str(link_d))
        res = self._plan(row="work")
        self.assertFalse(self._by_name(res, "link-dir")["go"])
        self.assertEqual(self._by_name(res, "link-dir")["reason"], "path")
        # Remove the symlink; the clean real directory goes.
        link_d.unlink()
        res = self._plan(row="work")
        self.assertTrue(self._by_name(res, "real-dir")["go"])
        self.assertEqual(self._by_name(res, "real-dir")["reason"], "ok")

    # spec: specs/ap/shelf.md#R4
    def test_gate2_used_recent_and_old(self):
        d, f = self._make_work("fresh-unit")
        # With real current time, both mtime and ctime are fresh -> "used".
        res_now = self._plan(row="work", now_ns=time.time_ns())
        self.assertEqual(self._by_name(res_now, "fresh-unit")["reason"], "used")
        # With future clock (+30d), the same unit goes.
        res_old = self._plan(row="work", now_ns=self.future_now_ns)
        self.assertTrue(self._by_name(res_old, "fresh-unit")["go"])
        self.assertEqual(self._by_name(res_old, "fresh-unit")["reason"], "ok")
        self.assertTrue(f.exists() and d.exists())

    # spec: specs/ap/shelf.md#R4
    def test_gate2_used_dir_new_ctime_old_files(self):
        d, f = self._make_work("ctime-dir")
        old_s = time.time() - 20 * DAY_S
        os.utime(f, (old_s, old_s))
        os.utime(d, (old_s, old_s))
        new_ctime_ns = self.future_now_ns - 1 * DAY_NS
        real_lstat = os.lstat

        class FakeStat:
            def __init__(self, st, ctime_ns):
                self.st_mode = st.st_mode
                self.st_dev = st.st_dev
                self.st_ino = st.st_ino
                self.st_nlink = st.st_nlink
                self.st_size = st.st_size
                self.st_mtime_ns = st.st_mtime_ns
                self.st_ctime_ns = ctime_ns

        def wrapped_lstat(path, *args, **kwargs):
            st = real_lstat(path, *args, **kwargs)
            if os.path.normpath(str(path)) == os.path.normpath(str(d)):
                return FakeStat(st, new_ctime_ns)
            return st

        with mock.patch("os.lstat", side_effect=wrapped_lstat):
            res = self._plan(row="work")
        self.assertFalse(self._by_name(res, "ctime-dir")["go"])
        self.assertEqual(self._by_name(res, "ctime-dir")["reason"], "used")
        # Same unit without the new ctime goes.
        res2 = self._plan(row="work")
        self.assertTrue(self._by_name(res2, "ctime-dir")["go"])

    # spec: specs/ap/shelf.md#R5
    def test_gate3_open_and_proc_unreadable(self):
        d, f = self._make_work("open-unit")
        pid_dir = self.root / "proc/4242"
        (pid_dir / "fd").mkdir(parents=True)
        os.symlink(str(f), str(pid_dir / "fd/3"))
        os.symlink(str(self.tmp), str(pid_dir / "cwd"))
        res = self._plan(row="work")
        self.assertFalse(self._by_name(res, "open-unit")["go"])
        self.assertEqual(self._by_name(res, "open-unit")["reason"], "open")
        # Mapped file via maps
        (pid_dir / "fd/3").unlink()
        (pid_dir / "maps").write_text(f"7f00-7f01 r--p 0 0:0 0 {f}\n", encoding="utf-8")
        res_map = self._plan(row="work")
        self.assertEqual(self._by_name(res_map, "open-unit")["reason"], "open")
        # Remove proc entry; unit goes.
        shutil.rmtree(pid_dir)
        res_ok = self._plan(row="work")
        self.assertTrue(self._by_name(res_ok, "open-unit")["go"])
        # Unreadable /proc -> "proc"
        proc_dir = self.root / "proc"
        with mock.patch("os.listdir", side_effect=PermissionError("denied")):
            res_unr = self._plan(row="work")
        self.assertTrue(proc_dir.exists())
        self.assertEqual(self._by_name(res_unr, "open-unit")["reason"], "proc")

    # spec: specs/ap/shelf.md#R6
    def test_gate4_named_sources_and_clean(self):
        d, f = self._make_work("named-unit")
        unit_file = self.root / "etc/systemd/system/job.service"
        unit_file.write_text(f"[Service]\nExecStart=/root/workspace/work/named-unit/notes.txt\n", encoding="utf-8")
        self.assertEqual(self._by_name(self._plan(row="work"), "named-unit")["reason"], "named")
        unit_file.unlink()
        cron_file = self.root / "etc/cron.d/job"
        cron_file.write_text("0 * * * * root /root/workspace/work/named-unit/notes.txt\n", encoding="utf-8")
        self.assertEqual(self._by_name(self._plan(row="work"), "named-unit")["reason"], "named")
        cron_file.unlink()
        settings = self.root / "root/.claude/settings.json"
        settings.write_text(json.dumps({"hook": "/root/workspace/work/named-unit"}), encoding="utf-8")
        self.assertEqual(self._by_name(self._plan(row="work"), "named-unit")["reason"], "named")
        settings.unlink()
        bin_link = self.root / "usr/local/bin/mytool"
        os.symlink(str(f), str(bin_link))
        self.assertEqual(self._by_name(self._plan(row="work"), "named-unit")["reason"], "named")
        bin_link.unlink()
        # Same unit with no reference goes.
        item = self._by_name(self._plan(row="work"), "named-unit")
        self.assertTrue(item["go"])
        self.assertEqual(item["reason"], "ok")

    # spec: specs/ap/shelf.md#R7
    def test_gate5_protected_word_remote_held_and_worktrees(self):
        # Protected word in path
        self._make_work("my-edu-notes")
        self.assertEqual(self._by_name(self._plan(row="work"), "my-edu-notes")["reason"], "protected")
        # Harmless dir whose repo remote contains "education-something.git"
        d_rem = self.root / "root/workspace/work/harmless-proj"
        bare_dir = self.tmp / "harmless.bare.git"
        _make_git_repo(d_rem / "repo", remote_url="https://example.invalid/org/education-something.git", bare_parent=bare_dir)
        self.assertEqual(self._by_name(self._plan(row="work"), "harmless-proj")["reason"], "protected")
        # Change remote to clean URL -> no longer protected, stays git (gate 7 rejects any repo).
        subprocess.run(["git", "-C", str(d_rem / "repo"), "remote", "set-url", "origin", "https://example.invalid/org/plain.git"], check=True)
        self.assertEqual(self._by_name(self._plan(row="work"), "harmless-proj")["reason"], "git")
        # held-paths.json (holds a subdirectory inside the unit)
        self._make_work("held-unit")
        held_file = self.root / "var/lib/agent-platform/archive/held-paths.json"
        held_file.write_text(json.dumps({"schema_version": 1, "held": ["/root/workspace/work/held-unit/sub"]}), encoding="utf-8")
        self.assertEqual(self._by_name(self._plan(row="work"), "held-unit")["reason"], "protected")
        held_file.write_text(json.dumps({"schema_version": 1, "held": []}), encoding="utf-8")
        self.assertTrue(self._by_name(self._plan(row="work"), "held-unit")["go"])
        # More than 200 held paths: nothing leaves, and the reason is said
        held_file.write_text(json.dumps({"schema_version": 1, "held": [f"/root/workspace/work/h{i}" for i in range(201)]}), encoding="utf-8")
        with mock.patch("sys.stderr", new_callable=io.StringIO) as err:
            self.assertEqual(self._by_name(self._plan(row="work"), "held-unit")["reason"], "protected")
        self.assertIn("held_paths_over_limit: held-paths.json names 201 paths and the shelf reads at most 200", err.getvalue())
        held_file.write_text(json.dumps({"schema_version": 1, "held": []}), encoding="utf-8")
        # A directory named real, at any depth or as the unit itself
        for name in ("has-real/try/x/real", "has-real-2/Real", "real"):
            self._make_work(name)
            self.assertEqual(self._by_name(self._plan(row="work"), name.split("/")[0])["reason"], "protected", name)
        self._make_work("surreal")
        self.assertTrue(self._by_name(self._plan(row="work"), "surreal")["go"])
        # protected-worktrees.json
        self._make_work("pwt-unit")
        wt_file = self.root / "etc/agent-platform/protected-worktrees.json"
        wt_file.write_text(json.dumps({"paths": ["/root/workspace/work/pwt-unit"]}), encoding="utf-8")
        self.assertEqual(self._by_name(self._plan(row="work"), "pwt-unit")["reason"], "protected")
        wt_file.write_text(json.dumps({"paths": []}), encoding="utf-8")
        self.assertTrue(self._by_name(self._plan(row="work"), "pwt-unit")["go"])

    # spec: specs/ap/shelf.md#R8
    def test_gate6_store_intent_hold_and_unreadable(self):
        self._make_work("store-unit")
        # Open intent
        _make_fake_ont(self.bin_dir, intents=[_obj("intent", "i1", {"status": "draft", "directory": "/root/workspace/work/store-unit"})])
        self.assertEqual(self._by_name(self._plan(row="work"), "store-unit")["reason"], "store")
        # Active hold on met intent
        _make_fake_ont(
            self.bin_dir,
            intents=[_obj("intent", "i1", {"status": "met", "directory": "/root/workspace/work/store-unit"})],
            holds=[_obj("hold", "h1", {"status": "active", "subject": {"object_type": "intent", "native_key": "i1"}, "effect": "pause"})],
        )
        self.assertEqual(self._by_name(self._plan(row="work"), "store-unit")["reason"], "store")
        # Store unreadable
        _make_fake_ont(self.bin_dir, fail=True)
        self.assertEqual(self._by_name(self._plan(row="work"), "store-unit")["reason"], "store")
        # Met intent, no hold -> goes.
        _make_fake_ont(self.bin_dir, intents=[_obj("intent", "i1", {"status": "met", "directory": "/root/workspace/work/store-unit"})])
        self.assertTrue(self._by_name(self._plan(row="work"), "store-unit")["go"])

    # spec: specs/ap/shelf.md#R9
    def test_gate7_git_dirty_stash_unpushed_linked_and_clean(self):
        self.assertFalse(hasattr(self.shelf, "git_repo_safe"))
        base = self.root / "root/workspace/work"
        _make_git_repo(base / "git-dirty/repo", dirty=True, bare_parent=self.tmp / "b1.git")
        _make_git_repo(base / "git-stash/repo", stash=True, bare_parent=self.tmp / "b2.git")
        _make_git_repo(base / "git-unpushed/repo", unpushed=True, bare_parent=self.tmp / "b3.git")
        _make_git_repo(base / "git-main-with-wt/repo", linked_wt=base / "git-linked-wt", bare_parent=self.tmp / "b4.git")
        _make_git_repo(base / "git-clean/repo", bare_parent=self.tmp / "b5.git")
        bare_unit = base / "git-bare/empty.git"
        bare_unit.mkdir(parents=True)
        subprocess.run(["git", "init", "--bare", "-b", "main", str(bare_unit)], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        # Keep bare remotes outside AP_SHELF_ROOT so they aren't units.
        res = self._plan(row="work")
        for name in ("git-dirty", "git-stash", "git-unpushed", "git-main-with-wt", "git-linked-wt", "git-clean", "git-bare"):
            item = self._by_name(res, name)
            self.assertFalse(item["go"], name)
            self.assertEqual(item["reason"], "git", name)
        # runs row also stays git on clean pushed clone.
        runs_clone = self.root / "var/lib/agent-platform/evals/intake/runs-clean-repo"
        _make_git_repo(runs_clone, bare_parent=self.tmp / "b6.git")
        ritem = self._by_name(self._plan(row="runs"), "runs-clean-repo")
        self.assertFalse(ritem["go"])
        self.assertEqual(ritem["reason"], "git")

    # spec: specs/ap/shelf.md#R10
    def test_gate8_keyfile_and_clean(self):
        d, _ = self._make_work("key-unit")
        for fname in (
            ".env", ".env.local", "app.env", "cert.pem", "priv.key", "store.p12",
            "store.pfx", "vault.kdbx", "trust.jks", "app.secret", "id_rsa", "id_ed25519",
            "id_ecdsa", "id_dsa", ".netrc", ".git-credentials", ".npmrc", ".pypirc",
            "credentials.json", ".credentials.json", "auth.json", "secrets.json",
            "service-account-x.json", "service-accountx.json", "token.json", "tokenx.json",
            "rclone.conf", ".ssh/known_hosts", ".gnupg/pubring.kbx",
        ):
            kf = d / fname
            kf.parent.mkdir(parents=True, exist_ok=True)
            kf.write_text("dummy\n", encoding="utf-8")
            item = self._by_name(self._plan(row="work"), "key-unit")
            self.assertFalse(item["go"], f"{fname} should stay")
            self.assertEqual(item["reason"], "keyfile", f"{fname} should be keyfile")
            kf.unlink()
            if kf.parent != d:
                kf.parent.rmdir()
        item = self._by_name(self._plan(row="work"), "key-unit")
        self.assertTrue(item["go"])
        self.assertEqual(item["reason"], "ok")

    # spec: specs/ap/shelf.md#R2
    def test_all_row_kinds_and_exclusions(self):
        # helium
        sid_ok = "11111111-1111-1111-1111-111111111111"
        sid_wal = "22222222-2222-2222-2222-222222222222"
        cli_root = self.root / "root/.agy-accounts/acct-a/.gemini/antigravity-cli"
        _make_agy_db(cli_root / "conversations" / f"{sid_ok}.db", "file:///root/workspace/work/safe-proj")
        (cli_root / "brain" / sid_ok).mkdir(parents=True)
        (cli_root / "brain" / sid_ok / "note.txt").write_text("ok", encoding="utf-8")
        _make_agy_db(cli_root / "conversations" / f"{sid_wal}.db", "file:///root/workspace/work/safe-proj")
        (cli_root / "conversations" / f"{sid_wal}.db-wal").write_bytes(b"pending")
        hres = self._plan(row="helium")
        self.assertTrue(self._by_name(hres, sid_ok)["go"])
        wal_item = self._by_name(hres, f"{sid_wal}.db")
        self.assertEqual(wal_item["reason"], "open")
        self.assertEqual(len(wal_item["paths"]), 2)

        # claude (plus homes exclusion + codex)
        proj = self.root / "root/.claude/projects/-root-workspace-work-safe-proj"
        proj.mkdir(parents=True)
        (proj / "sess-ok.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        (proj / "sess-ok").mkdir()
        (proj / "sess-ok/log.txt").write_text("x", encoding="utf-8")
        (proj / "sess-prot.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/edu-proj"}) + "\n", encoding="utf-8")
        homes_proj = self.root / "root/.claude/projects/homes"
        homes_proj.mkdir(parents=True)
        (homes_proj / "skip-me.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        codex_d = self.root / "root/.codex/sessions/2026/01"
        codex_d.mkdir(parents=True)
        (codex_d / "codex-ok.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        codex_homes = self.root / "root/.codex/sessions/2026/homes"
        codex_homes.mkdir(parents=True)
        (codex_homes / "skip-codex.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        cres = self._plan(row="claude")
        self.assertEqual(len(cres), 3)
        self.assertTrue(self._by_name(cres, "sess-ok")["go"])
        self.assertEqual(self._by_name(cres, "sess-prot.jsonl")["reason"], "protected")
        self.assertTrue(self._by_name(cres, "codex-ok.jsonl")["go"])

        # runs (exclusions: _base, reviews/kept, cases, host-cases.json, gate-mol*, current/previous)
        (self.root / "var/lib/agent-platform/evals/intake/old-eval").mkdir()
        (self.root / "var/lib/agent-platform/evals/intake/cases").mkdir()
        (self.root / "var/lib/agent-platform/evals/intake/host-cases.json").write_text("{}", encoding="utf-8")
        (self.root / "var/lib/agent-platform/evals/intake/gate-mol-base").mkdir()
        (self.root / "var/lib/agent-platform/reviews/kept").mkdir()
        (self.root / "var/lib/agent-platform/reviews/rev-old").mkdir()
        (self.root / "var/lib/agent-platform/units/_base").mkdir()
        (self.root / "var/lib/agent-platform/units/u-closed").mkdir()
        (self.root / "var/lib/agent-platform/units/u-open").mkdir()
        corpus = self.root / "var/lib/agent-platform/corpus-releases"
        (corpus / "r-cur").mkdir()
        (corpus / "r-prev").mkdir()
        (corpus / "r-old").mkdir()
        (corpus / "current.json").write_text(json.dumps({"release_id": "r-cur", "previous": "r-prev"}), encoding="utf-8")
        _make_fake_ont(self.bin_dir, units=[
            _obj("unit", "u-closed", {"state": "done"}),
            _obj("unit", "u-open", {"state": "draft"}),
        ])
        rres = self._plan(row="runs")
        names = {os.path.basename(r["paths"][0]) for r in rres}
        self.assertEqual(names, {"old-eval", "rev-old", "u-closed", "r-old"})
        self.assertTrue(all(r["go"] for r in rres))

        # dumps (keeps newest 3 and last day)
        dumps_dir = self.root / "var/lib/agent-platform/pg/dumps"
        base_s = self.future_now_ns / 1e9
        for idx, age_days in enumerate((0.5, 1.5, 2.5, 3.5, 5.0)):
            p = dumps_dir / f"ap-pg-2026120{idx}T000000Z.dump"
            p.write_bytes(b"dump")
            ts = base_s - age_days * DAY_S
            os.utime(p, (ts, ts))
        dres = self._plan(row="dumps")
        dnames = {os.path.basename(r["paths"][0]) for r in dres}
        self.assertEqual(dnames, {"ap-pg-20261203T000000Z.dump", "ap-pg-20261204T000000Z.dump"})
        self.assertTrue(all(r["go"] for r in dres))

    # spec: specs/ap/shelf.md#R11
    def test_cli_readonly_and_formats(self):
        self._make_work("cli-unit")
        before = _snapshot_tree(self.root)
        env = dict(os.environ)
        env["AP_SHELF_ROOT"] = str(self.root)
        env["PATH"] = f"{self.bin_dir}:{env.get('PATH', '')}"
        p_json = subprocess.run([str(SCRIPT), "plan", "--row", "work", "--json"], capture_output=True, text=True, env=env, check=True)
        objs = [json.loads(line) for line in p_json.stdout.strip().splitlines()]
        self.assertEqual(len(objs), 1)
        self.assertEqual(set(objs[0].keys()), {"row", "paths", "bytes", "files", "newest", "go", "reason"})
        self.assertEqual(objs[0]["reason"], "used")
        p_txt = subprocess.run([str(SCRIPT), "plan", "--row", "work"], capture_output=True, text=True, env=env, check=True)
        self.assertIn("work: go 0 units (0 bytes), stay 1 units", p_txt.stdout)
        self.assertIn("stay (top 1):", p_txt.stdout)
        after = _snapshot_tree(self.root)
        self.assertEqual(before, after)

    # spec: specs/ap/shelf.md#R3
    def test_gate1_hardlink_stays_path(self):
        d, f = self._make_work("hardlink-unit")
        other = self.tmp / "external-hardlink.txt"
        os.link(str(f), str(other))
        res = self._plan(row="work")
        item = self._by_name(res, "hardlink-unit")
        self.assertFalse(item["go"])
        self.assertEqual(item["reason"], "path")
        other.unlink()
        res2 = self._plan(row="work")
        item2 = self._by_name(res2, "hardlink-unit")
        self.assertTrue(item2["go"])
        self.assertEqual(item2["reason"], "ok")

    # spec: specs/ap/shelf.md#R7
    def test_protected_words(self):
        for word in ("student", "pupil", "lesson", "roster", "dailytest", "alimtalk"):
            self.assertIn(word, self.shelf.PROTECTED_WORDS)
            for name in (f"w-{word}-x", f"w-{word}s-x"):
                self._make_work(name)
                self.assertEqual(self._by_name(self._plan(row="work"), name)["reason"], "protected", name)
        self._make_work("my-art-notes")
        self.assertEqual(self._by_name(self._plan(row="work"), "my-art-notes")["reason"], "protected")
        for clean in ("part", "start", "artifact"):
            self._make_work(clean)
            self.assertTrue(self._by_name(self._plan(row="work"), clean)["go"], clean)
        self.assertTrue(self.shelf._config_val_protected("https://example.invalid/org/lessons.git"))
        self.assertTrue(self.shelf.name_protected("/root/workspace/work/lessons"))
        self.assertFalse(self.shelf.name_protected("/root/workspace/work/artifact"))

    # spec: specs/ap/shelf.md#R12
    def test_runs_and_work_cwds_and_closed_unit_intent_dir(self):
        d_run, _ = self._make_work("w-run-prot")
        (d_run / "a.run.json").write_text(json.dumps({"cwd": "/root/workspace/work/lessons"}), encoding="utf-8")
        d_bad, _ = self._make_work("w-run-bad")
        (d_bad / "b.run.json").write_text("{bad json", encoding="utf-8")
        d_nocwd, _ = self._make_work("w-run-nocwd")
        (d_nocwd / "c.run.json").write_text(json.dumps({"state": "done"}), encoding="utf-8")
        d_jsonl, _ = self._make_work("w-jsonl-prot")
        (d_jsonl / "s.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/my-art-notes"}) + "\n", encoding="utf-8")
        d_jclean, _ = self._make_work("w-jsonl-nocwd")
        (d_jclean / "s.jsonl").write_text(json.dumps({"msg": "ok"}) + "\n", encoding="utf-8")
        u_dir = self.root / "var/lib/agent-platform/units/u-prot"
        u_dir.mkdir(parents=True)
        (u_dir / "note.txt").write_text("ok\n", encoding="utf-8")
        r_dir = self.root / "var/lib/agent-platform/reviews/rev-prot"
        r_dir.mkdir(parents=True)
        (r_dir / "x.run.json").write_text(json.dumps({"cwd": "/root/workspace/work/students"}), encoding="utf-8")
        _make_fake_ont(
            self.bin_dir,
            intents=[_obj("intent", "i-prot", {"status": "met", "directory": "/root/workspace/work/lessons"})],
            units=[_obj("unit", "u-prot", {"state": "done", "intent": {"object_type": "intent", "native_key": "i-prot"}})],
        )
        wres = self._plan(row="work")
        for name in ("w-run-prot", "w-run-bad", "w-jsonl-prot"):
            self.assertEqual(self._by_name(wres, name)["reason"], "protected", name)
        for name in ("w-run-nocwd", "w-jsonl-nocwd"):
            self.assertTrue(self._by_name(wres, name)["go"], name)
        rres = self._plan(row="runs")
        self.assertEqual(self._by_name(rres, "rev-prot")["reason"], "protected")
        self.assertEqual(self._by_name(rres, "u-prot")["reason"], "protected")

    # spec: specs/ap/shelf.md#R5
    def test_gate3_open_claude_and_codex_cmdline_id(self):
        cid = "55555555-5555-5555-5555-555555555555"
        xid = "66666666-6666-6666-6666-666666666666"
        proj = self.root / "root/.claude/projects/-root-workspace-work-safe-proj"
        proj.mkdir(parents=True)
        (proj / f"{cid}.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        codex_d = self.root / "root/.codex/sessions/2026/02"
        codex_d.mkdir(parents=True)
        (codex_d / f"rollout-2026-02-01T00-00-00-{xid}.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        for pid, sid in (("5001", cid), ("5002", xid)):
            pdir = self.root / "proc" / pid
            (pdir / "fd").mkdir(parents=True)
            os.symlink(str(self.tmp), str(pdir / "cwd"))
            (pdir / "cmdline").write_bytes(f"agent\x00--resume\x00{sid}\x00".encode("utf-8"))
        cres = self._plan(row="claude")
        self.assertEqual(self._by_name(cres, f"{cid}.jsonl")["reason"], "open")
        self.assertEqual(self._by_name(cres, f"rollout-2026-02-01T00-00-00-{xid}.jsonl")["reason"], "open")

    # spec: specs/ap/shelf.md#R5
    def test_gate3_claude_sessions_json_open_and_proc(self):
        reg_id = "77777777-7777-7777-7777-777777777777"
        other_id = "88888888-8888-8888-8888-888888888888"
        proj = self.root / "root/.claude/projects/-root-workspace-work-safe-proj"
        proj.mkdir(parents=True)
        for sid in (reg_id, other_id):
            (proj / f"{sid}.jsonl").write_text(json.dumps({"cwd": "/root/workspace/work/safe-proj"}) + "\n", encoding="utf-8")
        sess_dir = self.root / "root/.claude/sessions"
        sess_dir.mkdir(parents=True)
        (sess_dir / "1234.json").write_text(json.dumps({"pid": 1234, "sessionId": reg_id}), encoding="utf-8")
        cres = self._plan(row="claude")
        self.assertEqual(self._by_name(cres, f"{reg_id}.jsonl")["reason"], "open")
        self.assertTrue(self._by_name(cres, f"{other_id}.jsonl")["go"])
        # Unparseable file keeps the whole claude row with reason "proc"
        bad_f = sess_dir / "bad.json"
        bad_f.write_text("{not json", encoding="utf-8")
        cres_bad = self._plan(row="claude")
        self.assertEqual(self._by_name(cres_bad, f"{reg_id}.jsonl")["reason"], "proc")
        self.assertEqual(self._by_name(cres_bad, f"{other_id}.jsonl")["reason"], "proc")
        # Unreadable file also keeps the whole claude row with reason "proc"
        bad_f.unlink()
        os.symlink("/nonexistent/missing.json", sess_dir / "dangling.json")
        cres_unr = self._plan(row="claude")
        self.assertEqual(self._by_name(cres_unr, f"{other_id}.jsonl")["reason"], "proc")

    def _claude_session(self, sid, cwd, project="-root-workspace-work-safe-proj"):
        proj = self.root / "root/.claude/projects" / project
        proj.mkdir(parents=True, exist_ok=True)
        f = proj / f"{sid}.jsonl"
        f.write_text(json.dumps({"cwd": cwd}) + "\n", encoding="utf-8")
        return f

    def _review(self, name, cwd="/root/workspace/work/lessons"):
        d = self.root / "var/lib/agent-platform/reviews" / name
        d.mkdir(parents=True)
        (d / "x.run.json").write_text(json.dumps({"cwd": cwd}), encoding="utf-8")
        return d

    # spec: specs/ap/shelf.md#R1
    def test_protected_days_belongs_to_the_table(self):
        days = {r["name"]: r.get("protected_days") for r in self.shelf.load_table(str(TABLE))}
        self.assertEqual(days, {"helium": 1, "claude": 3, "runs": 7, "work": None, "dumps": None})
        path = self.tmp / "table.json"
        row = {"name": "x", "units": "claude", "idle_days": 3}
        for units, value, good in (("claude", 45, True), ("claude", 3, True), ("work", 30, False), ("dumps", 30, False),
                                   ("claude", 2, False), ("claude", "30", False), ("claude", True, False), ("claude", None, False)):
            path.write_text(json.dumps({"rows": [dict(row, units=units, protected_days=value)]}), encoding="utf-8")
            if good:
                self.assertEqual(self.shelf.load_table(str(path))[0]["protected_days"], value)
            else:
                with self.assertRaises(ValueError, msg=(units, value)):
                    self.shelf.load_table(str(path))
        path.write_text(json.dumps({"rows": [dict(row, other=1)]}), encoding="utf-8")
        with self.assertRaises(ValueError):
            self.shelf.load_table(str(path))

    # spec: specs/ap/shelf.md#R25
    def test_what_only_a_word_protects_goes_after_thirty_days(self):
        sid, by_name, conv = (f"{c * 8}-{c * 4}-{c * 4}-{c * 4}-{c * 12}" for c in "abc")
        self._claude_session(sid, "/root/workspace/work/lessons")
        self._claude_session(by_name, "/root/workspace/work/safe-proj", project="-root-workspace-work-academy")
        cli = self.root / "root/.gemini/antigravity-cli"
        _make_agy_db(cli / f"conversations/{conv}.db", "file:///root/workspace/work/students")
        repo = self.root / "root/workspace/work/plain"
        _make_git_repo(repo, remote_url="https://example.invalid/org/academy-things.git", bare_parent=self.tmp / "plain.bare.git")
        self._review("rev-cwd")
        self._review("rev-repo", cwd="/root/workspace/work/plain/sub")
        self._review("rev-studio", cwd="/root/workspace/work/safe-proj")
        unit = self.root / "var/lib/agent-platform/units/u-prot"
        unit.mkdir()
        (unit / "note.txt").write_text("ok\n", encoding="utf-8")
        self._make_work("my-edu-notes")
        _make_fake_ont(
            self.bin_dir,
            intents=[_obj("intent", "i-prot", {"status": "met", "directory": "/root/workspace/work/lessons"})],
            units=[_obj("unit", "u-prot", {"state": "done", "intent": {"object_type": "intent", "native_key": "i-prot"}})],
        )
        names = (f"{sid}.jsonl", f"{by_name}.jsonl", f"{conv}.db", "rev-cwd", "rev-repo", "rev-studio", "u-prot")
        young = self._plan(now_ns=time.time_ns() + 30 * DAY_NS - 3600 * 10**9)
        old = self._plan(now_ns=time.time_ns() + 30 * DAY_NS)
        for name in names:
            self.assertEqual(self._by_name(young, name)["reason"], "protected", name)
            item = self._by_name(old, name)
            self.assertEqual((item["go"], item["reason"], item["word"]), (True, "ok", True), name)
        # The row `work` has no such day: its word holds for good
        ever = self._plan(row="work", now_ns=time.time_ns() + 4000 * DAY_NS)
        self.assertEqual(self._by_name(ever, "my-edu-notes")["reason"], "protected")

    # spec: specs/ap/shelf.md#R25
    def test_every_other_reason_still_holds_an_old_unit_with_a_word(self):
        held_file = self.root / "var/lib/agent-platform/archive/held-paths.json"
        wt_file = self.root / "etc/agent-platform/protected-worktrees.json"
        sid, nocwd, private, real = (f"{c * 8}-{c * 4}-{c * 4}-{c * 4}-{c * 12}" for c in "abcd")
        self._claude_session(sid, "/root/workspace/work/lessons/a")
        self._claude_session(private, "/root/workspace/work/safe-proj", project="-root-workspace-private-x")
        self._claude_session(real, "/root/workspace/work/safe-proj", project="-root-workspace-work-lessons-real-x")
        (self._claude_session(nocwd, "/x", project="-root-workspace-work-lessons-b")).write_text('{"msg":"ok"}\n', encoding="utf-8")
        (self._review("lesson-real") / "Try" / "Real").mkdir(parents=True)
        (self._review("lesson-bad") / "b.run.json").write_text("{bad json", encoding="utf-8")
        self._review("lesson-private", cwd="/root/workspace/private/x")
        self._review("lesson-real-cwd", cwd="/root/workspace/work/safe-proj/real/x")
        self._review("lesson-listed-unit", cwd="/root/workspace/work/safe-proj")
        (self._review("lesson-listed-inside") / "sub").mkdir()
        self._review("lesson-wt-unit")
        (self._review("lesson-key") / "auth.json").write_text("{}", encoding="utf-8")
        _make_git_repo(self._review("lesson-git") / "repo", bare_parent=self.tmp / "g.bare.git")
        broken = self.root / "root/workspace/work/broken"
        broken.mkdir()
        (broken / ".git").write_text("gitdir: /nowhere\n", encoding="utf-8")
        self._review("lesson-broken-repo", cwd="/root/workspace/work/broken")
        opened = self._review("lesson-open")
        (self.root / "proc/4242/fd").mkdir(parents=True)
        os.symlink(str(opened / "x.run.json"), str(self.root / "proc/4242/fd/3"))
        os.symlink(str(self.tmp), str(self.root / "proc/4242/cwd"))
        self._review("lesson-named")
        (self.root / "etc/cron.d/job").write_text("0 * * * * root /var/lib/agent-platform/reviews/lesson-named/run\n", encoding="utf-8")
        self._review("lesson-hold")
        self._review("lesson-free")
        held_file.write_text(json.dumps({"schema_version": 1, "held": [
            f"/root/.claude/projects/-root-workspace-work-safe-proj/{sid}.jsonl", "/var/lib/agent-platform/reviews/lesson-listed-unit",
            "/var/lib/agent-platform/reviews/lesson-listed-inside/sub"]}), encoding="utf-8")
        wt_file.write_text(json.dumps({"paths": ["/var/lib/agent-platform/reviews/lesson-wt-unit"]}), encoding="utf-8")
        _make_fake_ont(self.bin_dir, holds=[_obj("hold", "h1", {"status": "active", "effect": "keep lesson-hold", "subject": None})])
        now = time.time_ns() + 400 * DAY_NS
        want = {f"{sid}.jsonl": "protected", f"{nocwd}.jsonl": "protected", f"{private}.jsonl": "protected", f"{real}.jsonl": "protected",
                "lesson-real": "protected", "lesson-bad": "protected", "lesson-private": "protected", "lesson-real-cwd": "protected",
                "lesson-listed-unit": "protected", "lesson-listed-inside": "protected", "lesson-wt-unit": "protected",
                "lesson-broken-repo": "protected", "lesson-key": "keyfile", "lesson-git": "git", "lesson-open": "open",
                "lesson-named": "named", "lesson-hold": "store", "lesson-free": "ok"}
        res = self._plan(now_ns=now)
        self.assertEqual({n: self._by_name(res, n)["reason"] for n in want}, want)
        # The summary says how many old ones stay and why
        rows = self._table_with_thirty()
        text = self.shelf.format_text(*self.shelf.run_plan(rows, now_ns=now)).splitlines()
        summary = [x for x in text if x.startswith("  30 days old or more and staying")]
        self.assertEqual([x.split(" (")[0] for x in summary], ["  30 days old or more and staying: 0 units", "  30 days old or more and staying: 4 units", "  30 days old or more and staying: 13 units"])
        self.assertIn(": protected 3, protected by a listed path 1;", summary[1])
        self.assertIn(": git 1, keyfile 1, named 1, open 1, protected 5, protected by a listed path 3, store 1; going though a protected word or a listed directory stands there: 1 units", summary[2])
        # Lists that cannot be read, or a held list over its limit, hold every one of them
        for raw in ("{", json.dumps({"schema_version": 1, "held": [f"/root/workspace/work/h{i}" for i in range(201)]})):
            held_file.write_text(raw, encoding="utf-8")
            with mock.patch("sys.stderr", new_callable=io.StringIO):
                self.assertEqual(self._by_name(self._plan(now_ns=now), "lesson-free")["reason"], "protected")

    # spec: specs/ap/shelf.md#R25
    # spec: specs/ap/shelf.md#R12
    def test_a_listed_directory_holds_a_talk_that_worked_there_only_for_thirty_days(self):
        in_wt, in_held, by_slug, conv = (f"{c * 8}-{c * 4}-{c * 4}-{c * 4}-{c * 12}" for c in "abcd")
        self._claude_session(in_wt, "/root/workspace/work/plain/wt/a")
        self._claude_session(in_held, "/root/workspace/work/held-dir/sub")
        self._claude_session(by_slug, "/root/workspace/work/safe-proj", project="-root-workspace-work-held-dir")
        _make_agy_db(self.root / f"root/.gemini/antigravity-cli/conversations/{conv}.db", "file:///root/workspace/work/held-dir")
        self._review("rev-held", cwd="/root/workspace/work/held-dir")
        unit = self.root / "var/lib/agent-platform/units/u-held"
        unit.mkdir()
        (unit / "note.txt").write_text("ok\n", encoding="utf-8")
        d, _ = self._make_work("some-work")
        (d / "x.run.json").write_text(json.dumps({"cwd": "/root/workspace/work/held-dir"}), encoding="utf-8")
        self._make_work("held-dir")
        (self.root / "var/lib/agent-platform/archive/held-paths.json").write_text(
            json.dumps({"schema_version": 1, "held": ["/root/workspace/work/held-dir"]}), encoding="utf-8")
        (self.root / "etc/agent-platform/protected-worktrees.json").write_text(json.dumps({"paths": ["/root/workspace/work/plain/wt"]}), encoding="utf-8")
        _make_fake_ont(
            self.bin_dir,
            intents=[_obj("intent", "i-held", {"status": "met", "directory": "/root/workspace/work/held-dir"})],
            units=[_obj("unit", "u-held", {"state": "done", "intent": {"object_type": "intent", "native_key": "i-held"}})],
        )
        young = self._plan(now_ns=time.time_ns() + 30 * DAY_NS - 3600 * 10**9)
        old = self._plan(now_ns=time.time_ns() + 30 * DAY_NS)
        for name in (f"{in_wt}.jsonl", f"{in_held}.jsonl", f"{by_slug}.jsonl", f"{conv}.db", "rev-held", "u-held"):
            self.assertEqual(self._by_name(young, name)["reason"], "protected", name)
            item = self._by_name(old, name)
            self.assertEqual((item["go"], item["reason"], item["word"]), (True, "ok", True), name)
        # The row `work` keeps both: the listed directory, and the one whose run worked there
        ever = self._plan(row="work", now_ns=time.time_ns() + 4000 * DAY_NS)
        for name in ("held-dir", "some-work"):
            self.assertEqual(self._by_name(ever, name)["reason"], "protected", name)

    # spec: specs/ap/shelf.md#R7
    # spec: specs/ap/shelf.md#R25
    def test_a_session_of_real_or_private_stays_without_any_word(self):
        by_cwd, by_name, free = (f"{c * 8}-{c * 4}-{c * 4}-{c * 4}-{c * 12}" for c in "abc")
        self._claude_session(by_cwd, "/root/workspace/work/safe-proj/Real")
        self._claude_session(by_name, "/root/workspace/work/safe-proj", project="-root-workspace-work-safe-proj-real")
        self._claude_session(free, "/root/workspace/work/safe-proj/really", project="-root-workspace-work-safe-proj-really")
        (self.root / "root/workspace/work/plain").mkdir()
        (self.root / "root/workspace/work/safe-proj/real").mkdir(parents=True)
        os.symlink(str(self.root / "root/workspace/work/safe-proj/real"), str(self.root / "root/workspace/work/plain/link"))
        self._review("rev-link", cwd=str(self.root / "root/workspace/work/plain/link"))
        res = self._plan(now_ns=time.time_ns() + 400 * DAY_NS)
        for name, reason in ((f"{by_cwd}.jsonl", "protected"), (f"{by_name}.jsonl", "protected"), ("rev-link", "protected"), (f"{free}.jsonl", "ok")):
            self.assertEqual(self._by_name(res, name)["reason"], reason, name)

    # spec: specs/ap/shelf.md#R25
    def test_a_corpus_release_with_a_word_has_no_thirty_days(self):
        corpus = self.root / "var/lib/agent-platform/corpus-releases"
        for name in ("r-cur", "r-word", "r-free"):
            (corpus / name).mkdir()
        (corpus / "r-word" / "academy.md").write_text("x\n", encoding="utf-8")
        (corpus / "current.json").write_text(json.dumps({"release_id": "r-cur"}), encoding="utf-8")
        res = self._plan(row="runs", now_ns=time.time_ns() + 4000 * DAY_NS)
        self.assertEqual(self._by_name(res, "r-word")["reason"], "protected")
        self.assertEqual(self._by_name(res, "r-free")["reason"], "ok")

    # spec: specs/ap/shelf.md#R25
    def test_table_lets_a_protected_talk_go_with_its_idle_days(self):
        sid, held_sid, conv = (f"{c * 8}-{c * 4}-{c * 4}-{c * 4}-{c * 12}" for c in "abc")
        self._claude_session(sid, "/root/workspace/work/lessons")
        self._claude_session(held_sid, "/root/workspace/work/lessons")
        cli = self.root / "root/.gemini/antigravity-cli"
        _make_agy_db(cli / f"conversations/{conv}.db", "file:///root/workspace/work/students")
        self._review("rev-word")
        self._make_work("my-edu-notes")
        (self.root / "var/lib/agent-platform/archive/held-paths.json").write_text(
            json.dumps({"schema_version": 1, "held": [f"/root/.claude/projects/-root-workspace-work-safe-proj/{held_sid}.jsonl"]}), encoding="utf-8")
        rows = self.shelf.load_table(str(TABLE))
        base_ns = time.time_ns()
        for row_name, name, days in (("claude", f"{sid}.jsonl", 3), ("helium", f"{conv}.db", 1), ("runs", "rev-word", 7)):
            _, young = self.shelf.run_plan(rows, row_filter=row_name, now_ns=base_ns + days * DAY_NS - 3600 * 10**9)
            self.assertEqual(self._by_name(young, name)["reason"], "used", name)
            _, old = self.shelf.run_plan(rows, row_filter=row_name, now_ns=base_ns + days * DAY_NS)
            item = self._by_name(old, name)
            self.assertEqual((item["go"], item["reason"], item["word"]), (True, "ok", True), name)
        later_ns = base_ns + 400 * DAY_NS
        _, held_res = self.shelf.run_plan(rows, row_filter="claude", now_ns=later_ns)
        self.assertEqual(self._by_name(held_res, f"{held_sid}.jsonl")["reason"], "protected")
        _, work_res = self.shelf.run_plan(rows, row_filter="work", now_ns=later_ns)
        self.assertEqual(self._by_name(work_res, "my-edu-notes")["reason"], "protected")


if __name__ == "__main__":
    unittest.main()
