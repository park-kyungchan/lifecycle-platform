"""Tests for scripts/ap-shelf (second part: put, find, get, pass).

Synthetic filesystem tree and fake rclone/gpg/gcloud only; no network, no real host paths.
"""
import datetime
import fcntl
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import sqlite3
import stat
import subprocess
import tarfile
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "scripts" / "ap-shelf"

DAY_S = 86400
KEY_SENTINEL = "SENTINEL_SECRET_KEY_DO_NOT_LEAK_9f8e7d"
PASS_SENTINEL = "SENTINEL_PASSPHRASE_DO_NOT_LEAK_1a2b3c"
FIRST_LINE_SENTINEL = "FIRST_USER_REQUEST_ALPHA_BETA"
SECOND_LINE_SENTINEL = "SECOND_PRIVATE_SESSION_LINE_OMEGA"

FAKE_RCLONE = r"""#!/usr/bin/env bash
set -e
verb=$1
dir() { printf '%s/%s' "$REMOTE_DIR" "${1/:/\/}"; }
if [ -n "${RCLONE_FAIL_ALL:-}" ]; then exit 7; fi
case "$verb" in
  lsjson)
    if [ -n "${RCLONE_FAIL_LSJSON:-}" ]; then exit 7; fi
    d=$(dir "${!#}")
    if [ ! -d "$d" ]; then exit 3; fi
    python3 -I -c '
import hashlib, json, os, sys
d = sys.argv[1]; out = []
for n in sorted(os.listdir(d)):
    p = os.path.join(d, n)
    if not os.path.isfile(p): continue
    data = open(p, "rb").read()
    out.append({
        "Path": n, "Name": n, "Size": len(data),
        "MimeType": "application/octet-stream",
        "ModTime": "2026-12-30T00:00:00Z", "IsDir": False,
        "Hashes": {"md5": hashlib.md5(data).hexdigest()},
        "ID": "id-" + n,
    })
print(json.dumps(out))
' "$d" ;;
  rcat)
    if [ -n "${RCLONE_FAIL_RCAT:-}" ]; then cat > /dev/null; exit 7; fi
    f=$(dir "$2"); mkdir -p "${f%/*}"; cat > "$f" ;;
  cat)
    if [ -n "${RCLONE_FAIL_CAT:-}" ]; then exit 7; fi
    f=$(dir "$2")
    [ -f "$f" ] || exit 3
    cat -- "$f" ;;
  *) exit 9 ;;
esac
"""

FAKE_GPG = r"""#!/usr/bin/env bash
export LC_ALL=C
mode=""
while [ $# -gt 0 ]; do
  case "$1" in
    --homedir|--recipient-file) shift ;;
    --import) mode=imp; shift ;;
    --encrypt) mode=enc ;;
    --decrypt) mode=dec ;;
    --version) mode=ver ;;
  esac; shift
done
case "$mode" in
  ver) echo "gpg (GnuPG) 2.4.4-fake" ;;
  imp) exit 0 ;;
  enc)
    printf '\205\000\014\003\063\017\014\353\256\344\147\126\001\000\000\322\340\001FAKEPGP\n'
    cat ;;
  dec)
    python3 -I -c '
import sys
data = sys.stdin.buffer.read()
marker = b"FAKEPGP\n"
idx = data.find(marker)
if idx < 0: sys.exit(2)
sys.stdout.buffer.write(data[idx + len(marker):])
' ;;
  *) exit 9 ;;
esac
"""

FAKE_GCLOUD = r"""#!/usr/bin/env bash
if [ -n "${GCLOUD_FAIL:-}" ]; then exit 1; fi
printf '%s\n' "${FAKE_KEY_BODY:-SYNTHETIC_KEY}"
"""

FAKE_ZSTD = r"""#!/usr/bin/env bash
export LC_ALL=C
case "$*" in
  "--version") echo "zstd fake" ;;
  "-q -c") printf 'FAKEZSTD\n'; exec cat ;;
  "-d -q -c"|"-dc") IFS= read -r h; [ "$h" = FAKEZSTD ] || { cat > /dev/null; exit 1; }; exec cat ;;
  *) exit 9 ;;
esac
"""

FAKE_ONT = r"""#!/usr/bin/env python3
import json, sys
req = json.loads(sys.stdin.read() or "{}")
cmd = sys.argv[1] if len(sys.argv) > 1 else ""
if cmd == "search":
    print(json.dumps({"status": "ok", "result": {"basis": {"qualified": True}, "objects": [], "continuation": None}}))
elif cmd == "get":
    print(json.dumps({"status": "ok", "result": {"objects": []}}))
else:
    print(json.dumps({"status": "refused", "code": "bad_cmd"}))
"""


def _load_shelf():
    loader = importlib.machinery.SourceFileLoader("ap_shelf_put_mod", str(SCRIPT))
    spec = importlib.util.spec_from_loader("ap_shelf_put_mod", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _write_secure_json(path, obj):
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(json.dumps(obj), encoding="utf-8")
    os.chmod(path, 0o600)


def _set_old(path, age_days=10, exact_ns=None):
    ts_ns = exact_ns if exact_ns is not None else int((time.time() - age_days * DAY_S) * 1e9)
    os.utime(path, ns=(ts_ns, ts_ns), follow_symlinks=False)
    return ts_ns


def _tree_snapshot(root):
    """Capture relative tree metadata (type, mode, link_target, size, sha256, mtime_ns)."""
    snap = {}
    root = str(root)
    for dirpath, dirnames, filenames in os.walk(root, followlinks=False):
        dirnames.sort()
        filenames.sort()
        for name in list(dirnames) + list(filenames):
            full = os.path.join(dirpath, name)
            rel = os.path.relpath(full, root)
            st = os.lstat(full)
            if stat.S_ISLNK(st.st_mode):
                snap[rel] = ("link", os.readlink(full))
            elif stat.S_ISDIR(st.st_mode):
                snap[rel] = ("dir", stat.S_IMODE(st.st_mode), st.st_mtime_ns)
            elif stat.S_ISREG(st.st_mode):
                with open(full, "rb") as f:
                    sha = hashlib.sha256(f.read()).hexdigest()
                snap[rel] = ("file", stat.S_IMODE(st.st_mode), st.st_size, sha, st.st_mtime_ns)
    return snap


def _make_fake_env(base):
    root = base / "fs"
    state = base / "state"
    remote = base / "remote"
    bin_dir = base / "bin"
    shm = base / "shm"
    for d in (root, state, remote, bin_dir, shm):
        d.mkdir(parents=True, exist_ok=True)
    os.chmod(state, 0o700)
    os.chmod(shm, 0o700)

    # Required shelf discovery roots & valid empty security configs
    for rel in (
        "root/.agy-accounts",
        "root/.gemini/antigravity-cli",
        "root/.claude/projects",
        "root/.codex/sessions",
        "var/lib/agent-platform/evals/intake",
        "var/lib/agent-platform/units",
        "var/lib/agent-platform/reviews",
        "var/lib/agent-platform/corpus-releases",
        "root/workspace/work",
        "root/workspace/archive",
        "var/lib/agent-platform/pg/dumps",
        "root/workspace/private",
        "proc",
        "etc/systemd/system",
        "etc/cron.d",
        "usr/local/bin",
        "root/.local/bin",
    ):
        (root / rel).mkdir(parents=True, exist_ok=True)

    _write_secure_json(root / "var/lib/agent-platform/archive/held-paths.json", {"schema_version": 1, "held": []})
    _write_secure_json(root / "etc/agent-platform/protected-worktrees.json", {"paths": []})
    _write_secure_json(root / "root/.claude/settings.json", {})

    # Recipient and backup config
    rcp = base / "recipient.pub"
    rcp.write_text("PUBKEY\n", encoding="utf-8")
    os.chmod(rcp, 0o600)
    cfg = base / "backup.json"
    _write_secure_json(cfg, {"remote": "r:shelf", "recipient": str(rcp)})

    # Fake executables
    for name, body in (
        ("rclone", FAKE_RCLONE),
        ("gpg", FAKE_GPG),
        ("gpgconf", "#!/bin/sh\nexit 0\n"),
        ("gcloud", FAKE_GCLOUD),
        ("ont", FAKE_ONT),
    ):
        p = bin_dir / name
        p.write_text(body, encoding="utf-8")
        os.chmod(p, 0o755)
    if shutil.which("zstd") is None:
        p = bin_dir / "zstd"
        p.write_text(FAKE_ZSTD, encoding="utf-8")
        os.chmod(p, 0o755)

    env = {
        "PATH": f"{bin_dir}:{os.environ.get('PATH', '/usr/bin:/bin')}",
        "HOME": str(base),
        "AP_SHELF_ROOT": str(root),
        "AP_SHELF_STATE": str(state),
        "AP_BACKUP_CONFIG": str(cfg),
        "AP_DRILL_SHM_BASE": str(shm),
        "AP_DRILL_SECRET": "fake-secret",
        "AP_DRILL_PROJECT": "fake-project",
        "AP_DRILL_VERSION": "1",
        "REMOTE_DIR": str(remote),
        "FAKE_KEY_BODY": KEY_SENTINEL,
        "LC_ALL": "C",
    }
    return root, state, remote, env


class ApShelfPutTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-shelf-put-test-"))
        self.root, self.state, self.remote, self.env = _make_fake_env(self.tmp)
        self.shelf = _load_shelf()
        self.now_future_s = time.time() + 20 * DAY_S  # ensure ctime of freshly created fixtures is >7 days old

    def tearDown(self):
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _run_cli(self, *args, extra_env=None):
        env = dict(self.env)
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["python3", str(SCRIPT), *args],
            env=env, stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
        )

    def _make_work_unit(self, name="alpha-task", heading="Alpha Heading", age_days=10, rich=False):
        u = self.root / "root/workspace/work" / name
        u.mkdir(parents=True, exist_ok=True)
        (u / "START.md").write_text(f"# {heading}\n\nNotes here.\n", encoding="utf-8")
        if rich:
            exe = u / "run tool.sh"
            exe.write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
            os.chmod(exe, 0o755)
            hangul = u / "한글 문서 이름.txt"
            hangul.write_text("안녕하세요\n", encoding="utf-8")
            empty_dir = u / "empty dir 한글"
            empty_dir.mkdir()
            sub = u / "sub"
            sub.mkdir()
            (sub / "data.bin").write_bytes(b"\x00\x01\x02hello world\n" * 50)
            os.symlink("../START.md", sub / "link to start")
            # Set distinct old mtimes
            base_ns = int((time.time() - age_days * DAY_S) * 1e9)
            _set_old(exe, exact_ns=base_ns + 123_456_789)
            _set_old(hangul, exact_ns=base_ns + 234_567_000)
            _set_old(sub / "data.bin", exact_ns=base_ns + 345_678_901)
            _set_old(sub, exact_ns=base_ns + 111_000_000)
            _set_old(empty_dir, exact_ns=base_ns + 222_000_000)
            _set_old(u / "START.md", exact_ns=base_ns)
            _set_old(u, exact_ns=base_ns)
        else:
            _set_old(u / "START.md", age_days=age_days)
            _set_old(u, age_days=age_days)
        return u

    def _read_all_cards(self):
        p = self.state / "cards.jsonl"
        if not p.exists():
            return []
        return [json.loads(line) for line in p.read_text(encoding="utf-8").splitlines() if line.strip()]

    def _latest_cards(self):
        out = {}
        for c in self._read_all_cards():
            out[c["id"]] = c
        return out

    def _fake_clock_patches(self, utc_dt=None):
        """Patch time.time / time.time_ns / _utc_now so fresh ctimes look old and hour is controlled."""
        if utc_dt is None:
            utc_dt = datetime.datetime.fromtimestamp(self.now_future_s, tz=datetime.timezone.utc)
        ts = utc_dt.timestamp()
        return (
            mock.patch.dict(os.environ, self.env, clear=False),
            mock.patch.object(self.shelf, "_utc_now", return_value=utc_dt),
            mock.patch.object(time, "time", return_value=ts),
            mock.patch.object(time, "time_ns", return_value=int(ts * 1e9)),
        )

    def _capture_call(self, fn, *args, **kwargs):
        buf_out, buf_err = io.StringIO(), io.StringIO()
        with mock.patch("sys.stdout", buf_out), mock.patch("sys.stderr", buf_err):
            try:
                rc = fn(*args, **kwargs)
            except self.shelf.ShelfError as exc:
                rc = exc.exit_code
                buf_err.write(self.shelf._err_json(exc.code, exc.detail) + "\n")
            except SystemExit as exc:
                rc = exc.code if isinstance(exc.code, int) else 1
        return rc, buf_out.getvalue(), buf_err.getvalue()

    def _drive_objects(self):
        d = self.remote / "r" / "shelf"
        if not d.exists():
            return []
        return sorted(p for p in d.iterdir() if p.is_file())

    def _write_encrypted_raw(self, obj_name, tar_bytes):
        d = self.remote / "r" / "shelf"
        d.mkdir(parents=True, exist_ok=True)
        dest = d / obj_name
        z = subprocess.run(["zstd", "-q", "-c"], input=tar_bytes, stdout=subprocess.PIPE, check=True)
        g = subprocess.run(
            ["gpg", "--encrypt", "--recipient-file", str(self.tmp / "recipient.pub")],
            input=z.stdout, stdout=subprocess.PIPE, env=self.env, check=True,
        )
        dest.write_bytes(g.stdout)
        return len(g.stdout), hashlib.md5(g.stdout).hexdigest()

    # spec: specs/ap/shelf.md#R13
    # spec: specs/ap/shelf.md#R14
    # spec: specs/ap/shelf.md#R16
    # spec: specs/ap/shelf.md#R17
    # spec: specs/ap/shelf.md#R18
    # spec: specs/ap/shelf.md#R20
    # spec: specs/ap/shelf.md#R21
    def test_roundtrip_put_find_get_into_and_back(self):
        u = self._make_work_unit("rich-unit", heading="한글 Alpha Project", rich=True)
        orig_snap = _tree_snapshot(u)

        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4:
            rc, out, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 0, err)
        self.assertFalse(u.exists())
        self.assertEqual(stat.S_IMODE(os.lstat(self.state).st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(os.lstat(self.state / "cards.jsonl").st_mode), 0o600)

        cards = self._read_all_cards()
        states = [c["state"] for c in cards]
        self.assertEqual(states, ["sending", "proved", "aside", "deleting", "gone"])
        cid = cards[-1]["id"]
        self.assertEqual(cards[-1]["first_line"], "한글 Alpha Project")
        self.assertEqual(len(self._drive_objects()), 1)

        # find by id, old path, and first_line; get --into and get --back
        with p1, p2, p3, p4:
            rc, fout, ferr = self._capture_call(self.shelf.main, ["find", cid, "--json"])
            self.assertEqual(rc, 0, ferr)
            fdata = json.loads(fout)
            self.assertEqual(fdata["total"], 1)
            self.assertEqual(fdata["more"], 0)
            self.assertEqual(fdata["cards"][0]["id"], cid)

            rc, fout2, _ = self._capture_call(self.shelf.main, ["find", "rich-unit", "Alpha"])
            self.assertEqual(rc, 0)
            self.assertIn(cid, fout2)
            self.assertIn("한글 Alpha Project", fout2)

            # get --into
            into_dir = self.tmp / "restored-into"
            rc, gout, gerr = self._capture_call(self.shelf.main, ["get", cid, "--into", str(into_dir)])
            self.assertEqual(rc, 0, gerr)
            restored_unit = into_dir / str(u).lstrip("/")
            self.assertEqual(_tree_snapshot(restored_unit), orig_snap)

            # get --into refused when exists
            rc, _, gerr2 = self._capture_call(self.shelf.main, ["get", cid, "--into", str(into_dir)])
            self.assertEqual(rc, 2)
            self.assertIn("target_exists", gerr2)

            # get --back
            rc, bout, berr = self._capture_call(self.shelf.main, ["get", cid, "--back"])
            self.assertEqual(rc, 0, berr)
            self.assertTrue(u.exists())
            self.assertEqual(_tree_snapshot(u), orig_snap)

            # get --back refused when exists
            rc, _, berr2 = self._capture_call(self.shelf.main, ["get", cid, "--back"])
            self.assertEqual(rc, 2)
            self.assertIn("target_exists", berr2)

    # spec: specs/ap/shelf.md#R14
    # spec: specs/ap/shelf.md#R16
    def test_put_preview_gate_and_no_overwrite(self):
        u = self._make_work_unit("preview-unit", heading="Preview")
        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4:
            rc, out, err = self._capture_call(self.shelf.main, ["put", str(u)])
        self.assertEqual(rc, 0, err)
        self.assertTrue(u.exists())
        self.assertFalse((self.state / "cards.jsonl").exists())
        self.assertEqual(self._drive_objects(), [])
        self.assertIn("preview-unit", out)

        # Gate refusal (keyfile)
        bad = self._make_work_unit("bad-key-unit")
        (bad / ".env").write_text("SECRET=x\n", encoding="utf-8")
        with p1, p2, p3, p4:
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(bad), "--apply"])
        self.assertEqual(rc, 2)
        self.assertIn("keyfile", err)
        self.assertTrue(bad.exists())

        # FIFO entry rejected
        fifo_dir = self._make_work_unit("fifo-unit")
        os.mkfifo(fifo_dir / "pipe")
        with p1, p2, p3, p4:
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(fifo_dir), "--apply"])
        self.assertEqual(rc, 2)
        self.assertTrue(fifo_dir.exists())

        # Never overwrite an existing Drive object
        u2 = self._make_work_unit("dup-unit", heading="Dup")
        with p1, p2, p3, p4:
            rows = self.shelf.load_table()
            row = next(r for r in rows if r["name"] == "work")
            pr = self.shelf._prepare_unit(row, {"kind": "work", "root": str(self.root / "root/workspace/work"), "paths": [str(u2)]}, self.shelf._date_compact(self.shelf._utc_now()))
            obj_file = self.remote / "r" / "shelf" / f"{pr['id']}.tar.zst.gpg"
            obj_file.parent.mkdir(parents=True, exist_ok=True)
            obj_file.write_bytes(b"EXISTING-OBJECT")
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u2), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("object_exists", err)
        self.assertEqual(obj_file.read_bytes(), b"EXISTING-OBJECT")
        self.assertTrue(u2.exists())

    # spec: specs/ap/shelf.md#R19
    def test_crash_recovery_after_every_card_state(self):
        for crash_state in ("sending", "proved", "aside_moved", "aside_unmoved", "deleting"):
            with self.subTest(crash_state=crash_state):
                case_tmp = Path(tempfile.mkdtemp(prefix=f"ap-shelf-crash-{crash_state}-"))
                try:
                    root, state, remote, env = _make_fake_env(case_tmp)
                    u = root / "root/workspace/work" / f"u-{crash_state}"
                    u.mkdir(parents=True)
                    (u / "START.md").write_text("# Crash\n", encoding="utf-8")
                    (u / "data.txt").write_text("payload\n", encoding="utf-8")
                    snap = _tree_snapshot(u)

                    cid = f"work-20261230-11223344"
                    obj_name = f"{cid}.tar.zst.gpg"
                    obj_path = f"shelf/{obj_name}"
                    obj_bytes = b"FAKE-OBJECT-DATA"
                    obj_file = remote / "r" / "shelf" / obj_name
                    obj_file.parent.mkdir(parents=True, exist_ok=True)
                    obj_file.write_bytes(obj_bytes)
                    obj_md5 = hashlib.md5(obj_bytes).hexdigest()

                    aside_p = u.parent / f".shelf-{cid}-0"
                    moves = [{"old": str(u), "new": str(aside_p)}]
                    base_state = crash_state.split("_")[0]
                    card = {
                        "id": cid, "row": "work", "state": base_state,
                        "paths": [str(u)], "bytes": 16, "files": 2,
                        "first_line": "Crash", "list_sha256": "11" * 32, "manifest_sha256": "11" * 32,
                        "object": obj_path, "object_id": f"id-{obj_name}",
                        "object_size": len(obj_bytes), "object_md5": obj_md5,
                        "moves": moves, "date": "2026-12-30", "ts": "2026-12-30T01:00:00Z",
                    }
                    if crash_state in ("aside_moved", "deleting"):
                        os.rename(u, aside_p)
                    st_obj = self.shelf.ShelfState(str(state))
                    st_obj.append_card(card)

                    with mock.patch.dict(os.environ, env, clear=False):
                        rec_count, errs = self.shelf.recover_state(st_obj, remote="r")
                    self.assertEqual(errs, [])
                    self.assertEqual(rec_count, 1)
                    latest = st_obj.read_cards()[0][cid]
                    if crash_state in ("sending", "proved"):
                        self.assertEqual(latest["state"], "abandoned")
                        self.assertTrue(u.exists())
                        self.assertEqual(_tree_snapshot(u), snap)
                        self.assertTrue(obj_file.exists())
                    elif crash_state in ("aside_moved", "aside_unmoved"):
                        self.assertEqual(latest["state"], "stayed")
                        self.assertTrue(u.exists())
                        self.assertFalse(aside_p.exists())
                        self.assertEqual(_tree_snapshot(u), snap)
                    elif crash_state == "deleting":
                        self.assertEqual(latest["state"], "gone")
                        self.assertFalse(u.exists())
                        self.assertFalse(aside_p.exists())
                        self.assertTrue(obj_file.exists())
                finally:
                    shutil.rmtree(case_tmp, ignore_errors=True)

    # spec: specs/ap/shelf.md#R17
    def test_aside_file_changed_reverts_to_stayed(self):
        u = self._make_work_unit("chg-unit", heading="Changed")
        orig_rename = self.shelf.rename_noreplace

        def mutate_after_rename(old_p, new_p):
            orig_rename(old_p, new_p)
            if ".shelf-" in new_p:
                (Path(new_p) / "START.md").write_text("# Tampered\n", encoding="utf-8")

        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.object(self.shelf, "rename_noreplace", side_effect=mutate_after_rename):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("source_changed", err)
        self.assertTrue(u.exists())
        self.assertEqual(list(self._latest_cards().values())[0]["state"], "stayed")

    # spec: specs/ap/shelf.md#R17
    def test_aside_file_added_reverts_to_stayed(self):
        u = self._make_work_unit("add-unit", heading="Added")
        orig_rename = self.shelf.rename_noreplace

        def add_after_rename(old_p, new_p):
            orig_rename(old_p, new_p)
            if ".shelf-" in new_p:
                (Path(new_p) / "extra.txt").write_text("new file\n", encoding="utf-8")

        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.object(self.shelf, "rename_noreplace", side_effect=add_after_rename):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("source_changed", err)
        self.assertTrue(u.exists())
        self.assertTrue((u / "extra.txt").exists())
        self.assertEqual(list(self._latest_cards().values())[0]["state"], "stayed")

    # spec: specs/ap/shelf.md#R17
    def test_aside_file_opened_reverts_to_stayed(self):
        u = self._make_work_unit("open-unit", heading="Opened")
        orig_rename = self.shelf.rename_noreplace
        held = []

        def open_after_rename(old_p, new_p):
            orig_rename(old_p, new_p)
            if ".shelf-" in new_p:
                held.append(os.open(os.path.join(new_p, "START.md"), os.O_RDONLY))

        p1, p2, p3, p4 = self._fake_clock_patches()
        try:
            with p1, p2, p3, p4, mock.patch.object(self.shelf, "rename_noreplace", side_effect=open_after_rename):
                orig_scan = self.shelf.scan_proc

                def scan_real_after_aside():
                    if held:
                        st = os.fstat(held[0])
                        return {"ok": True, "open_inos": {(st.st_dev, st.st_ino)}, "cwds": set(), "map_paths": set(), "active_agy_ids": set()}
                    return orig_scan()

                with mock.patch.object(self.shelf, "scan_proc", side_effect=scan_real_after_aside):
                    rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        finally:
            for fd in held:
                os.close(fd)
        self.assertEqual(rc, 3)
        self.assertIn("open", err)
        self.assertTrue(u.exists())
        self.assertEqual(list(self._latest_cards().values())[0]["state"], "stayed")

    # spec: specs/ap/shelf.md#R16
    def test_corrupt_one_byte_on_drive_keeps_local(self):
        u = self._make_work_unit("corrupt-unit", heading="Corrupt")
        snap = _tree_snapshot(u)
        orig_stream = self.shelf.stream_upload

        def flip_one_byte(*args, **kwargs):
            md5_hex, size = orig_stream(*args, **kwargs)
            objs = self._drive_objects()
            data = bytearray(objs[0].read_bytes())
            data[-1] ^= 0xFF
            objs[0].write_bytes(bytes(data))
            return md5_hex, size

        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.object(self.shelf, "stream_upload", side_effect=flip_one_byte):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertTrue(u.exists())
        self.assertEqual(_tree_snapshot(u), snap)

    # spec: specs/ap/shelf.md#R17
    def test_old_place_taken_while_aside_cards_both(self):
        u = self._make_work_unit("taken-unit", heading="Taken")
        orig_rename = self.shelf.rename_noreplace

        def occupy_old_and_mutate(old_p, new_p):
            orig_rename(old_p, new_p)
            if ".shelf-" in new_p:
                os.makedirs(old_p)
                (Path(old_p) / "newcomer.txt").write_text("occupied\n", encoding="utf-8")
                (Path(new_p) / "START.md").write_text("# Trigger rollback\n", encoding="utf-8")

        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.object(self.shelf, "rename_noreplace", side_effect=occupy_old_and_mutate):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("both", err)
        card = list(self._latest_cards().values())[0]
        self.assertEqual(card["state"], "both")
        self.assertTrue((u / "newcomer.txt").exists())
        self.assertTrue(Path(card["moves"][0]["new"]).exists())

    # spec: specs/ap/shelf.md#R17
    # spec: specs/ap/shelf.md#R19
    def test_object_missing_on_drive_before_delete(self):
        u = self._make_work_unit("gone-obj-unit", heading="MissingObj")
        orig_rename = self.shelf.rename_noreplace

        def delete_drive_obj_after_rename(old_p, new_p):
            orig_rename(old_p, new_p)
            if ".shelf-" in new_p:
                for p in self._drive_objects():
                    p.unlink()

        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.object(self.shelf, "rename_noreplace", side_effect=delete_drive_obj_after_rename):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("remote_object_mismatch", err)
        self.assertTrue(u.exists())
        self.assertEqual(list(self._latest_cards().values())[0]["state"], "stayed")

        # Also in deleting recovery: missing object must prevent deleting aside files
        case_tmp = Path(tempfile.mkdtemp(prefix="ap-shelf-delmiss-"))
        try:
            root, state, _, env = _make_fake_env(case_tmp)
            aside = root / "root/workspace/work/.shelf-work-20261230-aabbccdd-0"
            aside.mkdir(parents=True)
            (aside / "keep.txt").write_text("safe\n", encoding="utf-8")
            st_obj = self.shelf.ShelfState(str(state))
            st_obj.append_card({
                "id": "work-20261230-aabbccdd", "row": "work", "state": "deleting",
                "paths": [str(root / "root/workspace/work/orig")],
                "bytes": 5, "files": 1, "first_line": "", "list_sha256": "aa" * 32,
                "object": "shelf/work-20261230-aabbccdd.tar.zst.gpg",
                "object_id": "id-missing", "object_size": 100, "object_md5": "00" * 16,
                "moves": [{"old": str(root / "root/workspace/work/orig"), "new": str(aside)}],
                "date": "2026-12-30", "ts": "2026-12-30T01:00:00Z",
            })
            with mock.patch.dict(os.environ, env, clear=False):
                _, errs = self.shelf.recover_state(st_obj, remote="r")
            self.assertEqual(len(errs), 1)
            self.assertTrue((aside / "keep.txt").exists())
            self.assertEqual(st_obj.read_cards()[0]["work-20261230-aabbccdd"]["state"], "deleting")
        finally:
            shutil.rmtree(case_tmp, ignore_errors=True)

    # spec: specs/ap/shelf.md#R16
    def test_drive_full_or_away_keeps_local(self):
        u = self._make_work_unit("full-unit", heading="DriveFull")
        snap = _tree_snapshot(u)
        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.dict(os.environ, {"RCLONE_FAIL_RCAT": "1"}, clear=False):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("remote_failed", err)
        self.assertTrue(u.exists())
        self.assertEqual(_tree_snapshot(u), snap)

        with p1, p2, p3, p4, mock.patch.dict(os.environ, {"RCLONE_FAIL_LSJSON": "1"}, clear=False):
            rc, _, err = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
        self.assertEqual(rc, 3)
        self.assertIn("remote_failed", err)
        self.assertTrue(u.exists())

    # spec: specs/ap/shelf.md#R13
    # spec: specs/ap/shelf.md#R16
    # spec: specs/ap/shelf.md#R17
    # spec: specs/ap/shelf.md#R18
    def test_disk_full_while_writing_card(self):
        for fail_state in ("sending", "proved", "aside", "deleting", "gone"):
            with self.subTest(fail_state=fail_state):
                case_tmp = Path(tempfile.mkdtemp(prefix=f"ap-shelf-enospc-{fail_state}-"))
                try:
                    root, state, _, env = _make_fake_env(case_tmp)
                    u = root / "root/workspace/work/enospc-unit"
                    u.mkdir(parents=True)
                    (u / "START.md").write_text("# DiskFull\n", encoding="utf-8")
                    _set_old(u / "START.md", age_days=10)
                    _set_old(u, age_days=10)
                    snap = _tree_snapshot(u)

                    orig_append = self.shelf.ShelfState.append_card

                    def fail_on_state(s_self, card):
                        if card.get("state") == fail_state:
                            raise OSError(28, "No space left on device")
                        return orig_append(s_self, card)

                    ts = time.time() + 20 * DAY_S
                    utc_dt = datetime.datetime.fromtimestamp(ts, tz=datetime.timezone.utc)
                    with (
                        mock.patch.dict(os.environ, env, clear=False),
                        mock.patch.object(self.shelf, "_utc_now", return_value=utc_dt),
                        mock.patch.object(time, "time", return_value=ts),
                        mock.patch.object(time, "time_ns", return_value=int(ts * 1e9)),
                        mock.patch.object(self.shelf.ShelfState, "append_card", fail_on_state),
                    ):
                        rc, _, _ = self._capture_call(self.shelf.main, ["put", str(u), "--apply"])
                    self.assertEqual(rc, 3)

                    # cards.jsonl stays valid JSONL; recovery leaves unit whole at old place or gone on Drive
                    st_obj = self.shelf.ShelfState(str(state))
                    latest, _ = st_obj.read_cards()
                    if fail_state in ("sending", "proved", "aside"):
                        self.assertTrue(u.exists())
                        self.assertEqual(_tree_snapshot(u), snap)
                    elif fail_state == "deleting":
                        # Still aside; recovery puts it back safely
                        with mock.patch.dict(os.environ, env, clear=False):
                            self.shelf.recover_state(st_obj, remote="r")
                        self.assertTrue(u.exists())
                        self.assertEqual(_tree_snapshot(u), snap)
                    elif fail_state == "gone":
                        # Deleted locally, card still 'deleting'; recovery marks 'gone'
                        self.assertFalse(u.exists())
                        self.assertEqual(list(latest.values())[0]["state"], "deleting")
                        with mock.patch.dict(os.environ, env, clear=False):
                            self.shelf.recover_state(st_obj, remote="r")
                        self.assertEqual(st_obj.read_cards()[0][list(latest.keys())[0]]["state"], "gone")
                finally:
                    shutil.rmtree(case_tmp, ignore_errors=True)

    # spec: specs/ap/shelf.md#R15
    def test_by_mtime_and_pass_refuses_it(self):
        # Old mtime, fresh ctime (created and removed a hard link)
        old_u = self._make_work_unit("old-mtime", heading="OldMtime", age_days=10)
        hl = old_u / "temp-link"
        os.link(old_u / "START.md", hl)
        os.unlink(hl)
        _set_old(old_u, age_days=10)
        # Re-check: mtime of START.md is 10d ago, ctime is now
        st = os.lstat(old_u / "START.md")
        self.assertGreater(st.st_ctime_ns, st.st_mtime_ns + 5 * DAY_S * 1_000_000_000)

        # Without --by-mtime: refused (used)
        r = self._run_cli("put", str(old_u), "--apply")
        self.assertEqual(r.returncode, 2)
        self.assertIn('"used"', r.stderr)
        self.assertTrue(old_u.exists())

        # New mtime unit: refused even with --by-mtime
        new_u = self._make_work_unit("new-mtime", heading="NewMtime", age_days=0)
        r = self._run_cli("put", str(new_u), "--by-mtime", "--apply")
        self.assertEqual(r.returncode, 2)
        self.assertIn('"used"', r.stderr)
        self.assertTrue(new_u.exists())

        # With --by-mtime: old mtime + fresh ctime goes through
        r = self._run_cli("put", str(old_u), "--by-mtime", "--apply")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertFalse(old_u.exists())

        # pass rejects --by-mtime
        r = self._run_cli("pass", "--by-mtime")
        self.assertEqual(r.returncode, 2)

    # spec: specs/ap/shelf.md#R21
    def test_get_refuses_unsafe_members(self):
        cases = [
            ("abs", [("/etc/passwd", "file", b"root\n", None)]),
            ("dotdot", [("a/../evil.txt", "file", b"bad\n", None)]),
            ("below_link", [("a/lnk", "link", None, "/tmp"), ("a/lnk/pwned", "file", b"bad\n", None)]),
        ]
        for label, members in cases:
            with self.subTest(case=label):
                entries = []
                for name, mtype, data, target in members:
                    entries.append({
                        "path": name,
                        "type": mtype,
                        "mode": 0o777 if mtype == "link" else 0o600,
                        "uid": 0, "gid": 0, "mtime_ns": 1700000000_000000000,
                        "size": len(data) if mtype == "file" else 0,
                        "link_target": target,
                        "sha256": hashlib.sha256(data).hexdigest() if mtype == "file" else None,
                    })
                manifest = self.shelf.canonical_list_bytes(entries)
                msha = hashlib.sha256(manifest).hexdigest()
                buf = io.BytesIO()
                with tarfile.open(fileobj=buf, mode="w|", format=tarfile.PAX_FORMAT) as tf:
                    ti = tarfile.TarInfo(self.shelf.MANIFEST_MEMBER)
                    ti.size, ti.mode = len(manifest), 0o600
                    tf.addfile(ti, io.BytesIO(manifest))
                    for (name, mtype, data, target), e in zip(members, entries):
                        ti = tarfile.TarInfo(name)
                        ti.mode, ti.uid, ti.gid = e["mode"], 0, 0
                        if mtype == "link":
                            ti.type = tarfile.SYMTYPE
                            ti.linkname = target
                            tf.addfile(ti)
                        else:
                            ti.size = len(data)
                            tf.addfile(ti, io.BytesIO(data))
                cid = f"work-20261230-000000{len(label):02x}"
                obj_name = f"{cid}.tar.zst.gpg"
                osize, omd5 = self._write_encrypted_raw(obj_name, buf.getvalue())
                st_obj = self.shelf.ShelfState(str(self.state))
                st_obj.append_card({
                    "id": cid, "row": "work", "state": "gone",
                    "paths": [str(self.root / "root/workspace/work" / label)],
                    "bytes": 0, "files": 1, "first_line": "",
                    "list_sha256": msha, "manifest_sha256": msha,
                    "object": f"shelf/{obj_name}", "object_id": f"id-{obj_name}",
                    "object_size": osize, "object_md5": omd5,
                    "date": "2026-12-30", "ts": "2026-12-30T01:00:00Z",
                })
                dest = self.tmp / f"unsafe-{label}"
                with mock.patch.dict(os.environ, self.env, clear=False):
                    rc, _, err = self._capture_call(self.shelf.main, ["get", cid, "--into", str(dest)])
                self.assertEqual(rc, 3)
                self.assertIn("member_unsafe", err)
                self.assertFalse(dest.exists())

    # spec: specs/ap/shelf.md#R22
    def test_pass_quiet_stop_lock_limit_and_grouping(self):
        u1 = self._make_work_unit("g1", heading="One")
        u2 = self._make_work_unit("g2", heading="Two")
        u3 = self._make_work_unit("g3", heading="Three")
        (u1 / "blob").write_bytes(b"a" * 400)
        (u2 / "blob").write_bytes(b"b" * 400)
        (u3 / "blob").write_bytes(b"c" * 400)

        # Quiet at 05:00 UTC
        quiet_dt = datetime.datetime(2027, 1, 20, 5, 0, 0, tzinfo=datetime.timezone.utc)
        p1, p2, p3, p4 = self._fake_clock_patches(quiet_dt)
        with p1, p2, p3, p4:
            rc, out, err = self._capture_call(self.shelf.main, ["pass"])
        self.assertEqual(rc, 0, err)
        self.assertEqual(len(out.strip().splitlines()), 1)
        self.assertIn("quiet", out)
        self.assertTrue(u1.exists())

        # STOP file
        run_dt = datetime.datetime(2027, 1, 20, 15, 0, 0, tzinfo=datetime.timezone.utc)
        stop_file = self.state / "STOP"
        stop_file.write_text("", encoding="utf-8")
        p1, p2, p3, p4 = self._fake_clock_patches(run_dt)
        with p1, p2, p3, p4:
            rc, out, err = self._capture_call(self.shelf.main, ["pass"])
        self.assertEqual(rc, 0, err)
        self.assertIn("stopped", out)
        stop_file.unlink()

        # Lock held
        lock_fd = os.open(self.state / "lock", os.O_RDWR | os.O_CREAT, 0o600)
        try:
            fcntl.flock(lock_fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            with p1, p2, p3, p4:
                rc, out, err = self._capture_call(self.shelf.main, ["pass"])
            self.assertEqual(rc, 0, err)
            self.assertIn("locked", out)
        finally:
            os.close(lock_fd)

        # Byte limit + grouping: 3 units of ~410B each, daily limit = 900B -> 2 units grouped in 1 object, 3rd stays
        unit_size = sum(f.stat().st_size for f in u1.rglob("*") if f.is_file())
        with p1, p2, p3, p4, mock.patch.object(self.shelf, "PASS_DAILY_BYTES", unit_size * 2 + 50):
            rc, out, err = self._capture_call(self.shelf.main, ["pass"])
        self.assertEqual(rc, 0, err)
        summary = json.loads(out.strip())
        self.assertEqual(summary["units"], 2)
        self.assertEqual(summary["bytes"], unit_size * 2)
        self.assertIn("free_before", summary)
        self.assertIn("free_after", summary)
        self.assertIn("reasons", summary)
        # Grouped into ONE archive object on Drive
        self.assertEqual(len(self._drive_objects()), 1)
        # Backup of cards.jsonl uploaded encrypted under shelf/cards/
        cards_dir = self.remote / "r" / "shelf" / "cards"
        self.assertTrue(cards_dir.exists())
        self.assertTrue(any(p.name.endswith(".gpg") for p in cards_dir.iterdir()))
        # Two units gone, one stayed
        gone_cards = [c for c in self._latest_cards().values() if c["state"] == "gone"]
        self.assertEqual(len(gone_cards), 2)
        self.assertEqual(gone_cards[0]["object"], gone_cards[1]["object"])
        self.assertNotEqual(gone_cards[0]["id"], gone_cards[1]["id"])
        # Retrieve one grouped unit individually
        rest = self.tmp / "from-group"
        with p1, p2, p3, p4:
            rc, _, gerr = self._capture_call(self.shelf.main, ["get", gone_cards[0]["id"], "--into", str(rest)])
        self.assertEqual(rc, 0, gerr)
        self.assertTrue((rest / gone_cards[0]["paths"][0].lstrip("/")).exists())

    # spec: specs/ap/shelf.md#R20
    # spec: specs/ap/shelf.md#R23
    def test_no_secret_or_session_leak_and_find_limit(self):
        # Claude session fixture
        proj = self.root / "root/.claude/projects/-tmp-safe"
        proj.mkdir(parents=True)
        sess = proj / "11111111-1111-4111-8111-111111111111.jsonl"
        lines = [
            json.dumps({"type": "user", "cwd": "/tmp/safe", "message": {"role": "user", "content": FIRST_LINE_SENTINEL}}),
            json.dumps({"type": "assistant", "message": {"role": "assistant", "content": SECOND_LINE_SENTINEL}}),
        ]
        sess.write_text("\n".join(lines) + "\n", encoding="utf-8")

        # Helium fixture with title and without title
        cli = self.root / "root/.agy-accounts/acct1/.gemini/antigravity-cli"
        db_titled = cli / "conversations/22222222-2222-4222-8222-222222222222.db"
        db_titled.parent.mkdir(parents=True, exist_ok=True)
        conn = sqlite3.connect(str(db_titled))
        conn.execute("CREATE TABLE meta (key TEXT, value TEXT)")
        conn.execute("INSERT INTO meta VALUES ('title', 'Helium Sample Title')")
        conn.commit()
        conn.close()
        self.assertEqual(self.shelf._extract_helium_title(str(db_titled)), "Helium Sample Title")

        db_empty = cli / "conversations/33333333-3333-4333-8333-333333333333.db"
        conn = sqlite3.connect(str(db_empty))
        conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
        conn.commit()
        conn.close()
        self.assertEqual(self.shelf._extract_helium_title(str(db_empty)), "")

        # Run put, get, find with key and passphrase sentinels in environment
        extra = {"FAKE_KEY_BODY": KEY_SENTINEL, "GPG_PASSPHRASE": PASS_SENTINEL}
        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4, mock.patch.dict(os.environ, extra, clear=False):
            rc, pout, perr = self._capture_call(self.shelf.main, ["put", str(sess), "--apply"])
            self.assertEqual(rc, 0, perr)
            for s in (KEY_SENTINEL, PASS_SENTINEL, FIRST_LINE_SENTINEL, SECOND_LINE_SENTINEL):
                self.assertNotIn(s, pout + perr)

            cid = list(self._latest_cards().keys())[0]
            rc, gout, gerr = self._capture_call(self.shelf.main, ["get", cid, "--into", str(self.tmp / "sess-out")])
            self.assertEqual(rc, 0, gerr)
            for s in (KEY_SENTINEL, PASS_SENTINEL, FIRST_LINE_SENTINEL, SECOND_LINE_SENTINEL):
                self.assertNotIn(s, gout + gerr)

            rc, fout, ferr = self._capture_call(self.shelf.main, ["find", "ALPHA_BETA"])
            self.assertEqual(rc, 0, ferr)
            self.assertIn(FIRST_LINE_SENTINEL, fout)
            for s in (KEY_SENTINEL, PASS_SENTINEL, SECOND_LINE_SENTINEL):
                self.assertNotIn(s, fout + ferr)

        # Verify find 20-line limit and more count
        st_obj = self.shelf.ShelfState(str(self.state))
        for i in range(25):
            st_obj.append_card({
                "id": f"work-20261230-000000{i:02x}", "row": "work", "state": "gone",
                "paths": [f"/root/workspace/work/bulk-{i}"], "bytes": i, "files": 1,
                "first_line": f"bulk entry {i}", "date": "2026-12-30",
                "ts": f"2026-12-30T00:{i:02d}:00Z",
            })
        with mock.patch.dict(os.environ, self.env, clear=False):
            rc, fout, _ = self._capture_call(self.shelf.main, ["find", "bulk"])
        self.assertEqual(rc, 0)
        lines_out = fout.strip().splitlines()
        self.assertEqual(len(lines_out), 21)
        self.assertIn("5 more", lines_out[-1])

    # spec: specs/ap/shelf.md#R14
    def test_put_row_limit_bytes(self):
        u1 = self._make_work_unit("lim1", heading="L1")
        u2 = self._make_work_unit("lim2", heading="L2")
        (u1 / "blob").write_bytes(b"x" * 200)
        (u2 / "blob").write_bytes(b"y" * 200)
        unit_size = sum(f.stat().st_size for f in u1.rglob("*") if f.is_file())
        p1, p2, p3, p4 = self._fake_clock_patches()
        with p1, p2, p3, p4:
            rc, out, err = self._capture_call(
                self.shelf.main, ["put", "--row", "work", "--limit-bytes", str(unit_size + 10), "--apply"]
            )
        self.assertEqual(rc, 0, err)
        res = json.loads(out.strip())
        self.assertEqual(res["units"], 1)


if __name__ == "__main__":
    unittest.main()
