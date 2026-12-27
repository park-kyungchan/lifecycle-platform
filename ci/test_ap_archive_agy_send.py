#!/usr/bin/env python3
"""Deciding table test for Order A: agy-sessions verdict, protected words, age 1 day, and bounds (R63).

Scratch directories only; fake rclone/gpg/zstd stream readback; no network, no real paths.
"""
import datetime
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")
NOW = datetime.datetime(2026, 12, 20, 8, 0, 0, tzinfo=datetime.timezone.utc)
NOW_ISO = "2026-12-20T08:00:00Z"
DAY = 86400
OLD_TS = int(NOW.timestamp()) - 10 * DAY
ALL_PROTECTED_WORDS = ("edu", "phone", "acad", "academy", "education", "studio", "music")
PLACES = ("address", "realpath", "remote", "held")

UUID_N = "aaaaaaaa-aaaa-4aaa-8aaa-aaaaaaaaaaaa"
UUID_S = "bbbbbbbb-bbbb-4bbb-8bbb-bbbbbbbbbbbb"
UUID_B1 = "cccccccc-cccc-4ccc-8ccc-cccccccccccc"
UUID_B2 = "dddddddd-dddd-4ddd-8ddd-dddddddddddd"
UUID_B3 = "eeeeeeee-eeee-4eee-8eee-eeeeeeeeeeee"


def _load_mod(name, path):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


ap = _load_mod("ap_archive_agy_send_mod", TOOL)


def _varint(n):
    out = bytearray()
    while n >= 0x80:
        out.append((n & 0x7f) | 0x80)
        n >>= 7
    out.append(n)
    return bytes(out)


def _write_ts(path, data, ts):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    os.chmod(path, 0o600)
    os.utime(path, (ts, ts))
    return path


def _make_db(path, uris, ts=OLD_TS):
    import sqlite3
    os.makedirs(os.path.dirname(path), exist_ok=True)
    if os.path.lexists(path):
        os.unlink(path)
    conn = sqlite3.connect(path)
    conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
    for u in uris:
        b = u.encode("utf-8")
        conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (_varint(len(b)) + b,))
    conn.commit()
    conn.close()
    os.chmod(path, 0o600)
    os.utime(path, (ts, ts))
    return path


def _make_git_repo(path, remote_url):
    os.makedirs(path, exist_ok=True)
    env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
    subprocess.run(["git", "init", "-q", path], check=True, env=env, stdin=subprocess.DEVNULL)
    subprocess.run(["git", "-C", path, "remote", "add", "origin", remote_url],
                   check=True, env=env, stdin=subprocess.DEVNULL)


def _unit_paths(agy_root, sid):
    cli = os.path.join(agy_root, "acct1", ".gemini", "antigravity-cli")
    return os.path.join(cli, "conversations", f"{sid}.db"), os.path.join(cli, "brain", sid)


def _make_unit(agy_root, sid, uris, ts=OLD_TS, body=b"note\n"):
    db, brain = _unit_paths(agy_root, sid)
    _make_db(db, uris, ts=ts)
    note = _write_ts(os.path.join(brain, "log.txt"), body, ts)
    os.utime(brain, (ts, ts))
    return [db, note]


def _set_held(state_dir, held_list):
    p = os.path.join(state_dir, "held-paths.json")
    with open(p, "w", encoding="utf-8") as f:
        json.dump({"schema_version": 1, "held": held_list}, f)
    os.chmod(p, 0o600)


FAKE_RCLONE = r"""#!/usr/bin/env bash
verb=$1; dir() { printf '%s/%s' "$REMOTE_DIR" "${1/:/\/}"; }
case "$verb" in
  lsjson)
    d=$(dir "${!#}"); mkdir -p "$d"
    python3 -I -c '
import hashlib, json, os, sys
d = sys.argv[1]; out = []
for n in sorted(os.listdir(d)):
    data = open(os.path.join(d, n), "rb").read()
    out.append({"Path": n, "Name": n, "Size": len(data), "MimeType": "application/octet-stream",
                "ModTime": "2026-12-20T00:00:00Z", "IsDir": False,
                "Hashes": {"md5": hashlib.md5(data).hexdigest()}, "ID": "id-" + n})
print(json.dumps(out))
' "$d" ;;
  rcat) f=$(dir "$2"); mkdir -p "${f%/*}"; cat > "$f" ;;
  cat) cat -- "$(dir "$2")" ;;
  *) exit 9 ;;
esac
"""

FAKE_GPG = r"""#!/usr/bin/env bash
export LC_ALL=C
mode=""
while [ $# -gt 0 ]; do
  case "$1" in
    --homedir|--recipient-file|--import) shift ;;
    --encrypt) mode=enc ;;
    --decrypt) mode=dec ;;
    --version) mode=ver ;;
  esac; shift
done
case "$mode" in
  ver) echo "gpg (GnuPG) 2.4.4-fake" ;;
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


FAKE_ZSTD = r"""#!/usr/bin/env bash
export LC_ALL=C
case "$*" in
  "--version") echo "zstd fake" ;;
  "-q -c") printf 'FAKEZSTD\n'; exec cat ;;
  "-d -q -c"|"-dc") IFS= read -r h; [ "$h" = FAKEZSTD ] || { cat > /dev/null; exit 1; }; exec cat ;;
  *) exit 9 ;;
esac
"""


def _build_cells():
    cells = []
    for w in ALL_PROTECTED_WORDS:
        for place in PLACES:
            cells.append((f"word_{w}_{place}", w, place))
    for name in (
        "gone_neutral_parent",
        "gone_protected_parent",
        "gone_protected_name",
        "no_address",
        "broken_db",
        "filled_wal",
        "stray_file",
        "open_file",
        "active_id",
        "hardlink",
        "age_1d_minus_1s",
        "age_1d_exact",
        "bound",
    ):
        cells.append((name, None, None))
    return cells


class AgySendTableTest(unittest.TestCase):
    # spec: specs/ap/archive.md#R63
    def _make_env(self, root):
        b = os.path.join(root, "bin")
        st = os.path.join(root, "state")
        pr = os.path.join(root, "proc")
        agy = os.path.join(root, "agy")
        rem = os.path.join(root, "remote")
        priv = os.path.join(root, "priv")
        for d in (b, st, pr, agy, rem, priv):
            os.makedirs(d, mode=0o700, exist_ok=True)
        for name, body in (("rclone", FAKE_RCLONE), ("gpg", FAKE_GPG), ("gpgconf", "#!/bin/sh\nexit 0\n")):
            p = os.path.join(b, name)
            with open(p, "w", encoding="utf-8") as f:
                f.write(body)
            os.chmod(p, 0o755)
        if shutil.which("zstd") is None:
            p = os.path.join(b, "zstd")
            with open(p, "w", encoding="utf-8") as f:
                f.write(FAKE_ZSTD)
            os.chmod(p, 0o755)
        rcp = _write_ts(os.path.join(root, "rcp.pub"), b"PUB\n", OLD_TS)
        cfg = _write_ts(os.path.join(root, "cfg.json"),
                        json.dumps({"remote": "r:vps-store-backup-enc", "recipient": rcp}).encode(), OLD_TS)
        _set_held(st, [])
        env = {
            "PATH": b + ":" + os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": root,
            "AP_BACKUP_CONFIG": cfg,
            "AP_ARCHIVE_STATE": st,
            "AP_ARCHIVE_AGY_ACCOUNTS": agy,
            "AP_ARCHIVE_PROC": pr,
            "AP_ARCHIVE_PRIVATE": priv,
            "AP_ARCHIVE_NOW": NOW_ISO,
            "AP_ARCHIVE_WORK56": "0",
            "REMOTE_DIR": rem,
            "LC_ALL": "C",
        }
        return env, st, pr, agy, rem

    def _upload(self, cls="agy-sessions"):
        made = []
        orig_init = ap.State.__init__

        def track_init(s):
            orig_init(s)
            made.append(s)

        with mock.patch.object(ap.State, "__init__", track_init):
            try:
                return ap.do_upload(cls, NOW)
            finally:
                for s in made:
                    if getattr(s, "lock_fd", None) is not None:
                        try:
                            os.close(s.lock_fd)
                        except OSError:
                            pass
                        s.lock_fd = None

    def _read_stream_members(self, rem, rec, zstd_bin="zstd"):
        rname, obj_rel = rec["remote"].split(":", 1)
        obj_path = os.path.join(rem, rname, obj_rel)
        with open(obj_path, "rb") as f:
            raw = f.read()
        marker = b"FAKEPGP\n"
        self.assertIn(marker, raw)
        zst_bytes = raw[raw.index(marker) + len(marker):]
        tar_bytes = subprocess.run(
            [zstd_bin, "-d", "-q", "-c"], input=zst_bytes, stdout=subprocess.PIPE, check=True
        ).stdout
        members = []
        with tarfile.open(fileobj=io.BytesIO(tar_bytes), mode="r:") as tf:
            for m in tf.getmembers():
                if m.name == "manifest.jsonl":
                    mf = tf.extractfile(m).read()
                    self.assertEqual(hashlib.sha256(mf).hexdigest(), rec["sha256"])
                else:
                    members.append(m.name)
        return sorted(members)

    # spec: specs/ap/archive.md#R63
    def test_deciding_table(self):
        cells = _build_cells()
        self.assertEqual(len(cells), 41)

        for cname, word, place in cells:
            with self.subTest(cell=cname), tempfile.TemporaryDirectory(prefix="ap-agy-tbl-") as tmp:
                env, st, pr, agy, rem = self._make_env(tmp)
                neutral_dir = os.path.join(tmp, "neutral-work")
                os.makedirs(neutral_dir, exist_ok=True)
                neutral_files = _make_unit(agy, UUID_N, [f"file://{neutral_dir}"], ts=OLD_TS, body=b"n\n")
                want_files = list(neutral_files)
                want_kept = 0
                want_left = (0, 0)
                later_go = False
                cleanup_later = None
                bound_patch = None

                if word is not None:
                    want_kept = 1
                    if place == "address":
                        d = os.path.join(tmp, "addr", f"p-{word}-dir")
                        os.makedirs(d, exist_ok=True)
                        _make_unit(agy, UUID_S, [f"file://{d}"], ts=OLD_TS)
                    elif place == "realpath":
                        real_d = os.path.join(tmp, "real", f"p-{word}-dir")
                        link_d = os.path.join(tmp, "alias-plain")
                        os.makedirs(real_d, exist_ok=True)
                        os.symlink(real_d, link_d)
                        _make_unit(agy, UUID_S, [f"file://{link_d}"], ts=OLD_TS)
                    elif place == "remote":
                        repo_d = os.path.join(tmp, "repo-plain")
                        _make_git_repo(repo_d, f"https://example.com/{word}/proj.git")
                        _make_unit(agy, UUID_S, [f"file://{repo_d}"], ts=OLD_TS)
                    elif place == "held":
                        plain_d = os.path.join(tmp, "h-plain")
                        os.makedirs(plain_d, exist_ok=True)
                        held_alias = os.path.join(tmp, f"held-{word}")
                        os.symlink(plain_d, held_alias)
                        _set_held(st, [held_alias])
                        _make_unit(agy, UUID_S, [f"file://{plain_d}"], ts=OLD_TS)
                elif cname == "gone_neutral_parent":
                    subj_files = _make_unit(agy, UUID_S, [f"file://{neutral_dir}/missing-sub"], ts=OLD_TS)
                    want_files.extend(subj_files)
                elif cname == "gone_protected_parent":
                    p_repo = os.path.join(tmp, "parent-plain")
                    _make_git_repo(p_repo, "https://example.com/studio/proj.git")
                    _make_unit(agy, UUID_S, [f"file://{p_repo}/missing-sub"], ts=OLD_TS)
                    want_kept = 1
                elif cname == "gone_protected_name":
                    _make_unit(agy, UUID_S, [f"file://{neutral_dir}/missing-music"], ts=OLD_TS)
                    want_kept = 1
                elif cname == "no_address":
                    _make_unit(agy, UUID_S, [], ts=OLD_TS)
                    want_kept = 1
                elif cname == "broken_db":
                    db, brain = _unit_paths(agy, UUID_S)
                    _write_ts(db, b"not-a-sqlite-db", OLD_TS)
                    _write_ts(os.path.join(brain, "log.txt"), b"x\n", OLD_TS)
                    os.utime(brain, (OLD_TS, OLD_TS))
                    want_kept = 1
                elif cname == "filled_wal":
                    db, _ = _unit_paths(agy, UUID_S)
                    _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=OLD_TS)
                    _write_ts(db + "-wal", b"wal-bytes", OLD_TS)
                    want_kept = 1
                elif cname == "stray_file":
                    db, _ = _unit_paths(agy, UUID_S)
                    _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=OLD_TS)
                    _write_ts(db[:-3] + ".pb", b"pb", OLD_TS)
                    want_kept = 1
                elif cname == "open_file":
                    db, _ = _unit_paths(agy, UUID_S)
                    subj_files = _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=OLD_TS)
                    fd_dir = os.path.join(pr, "500", "fd")
                    os.makedirs(fd_dir, exist_ok=True)
                    fd_link = os.path.join(fd_dir, "3")
                    os.symlink(db, fd_link)
                    want_kept = 1
                    later_go = True
                    cleanup_later = lambda l=fd_link: os.unlink(l)
                elif cname == "active_id":
                    subj_files = _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=OLD_TS)
                    pdir = os.path.join(pr, "501")
                    os.makedirs(os.path.join(pdir, "fd"), exist_ok=True)
                    cmd = os.path.join(pdir, "cmdline")
                    with open(cmd, "wb") as f:
                        f.write(f"agy --session {UUID_S}\x00".encode())
                    want_kept = 1
                    later_go = True
                    cleanup_later = lambda c=cmd: os.unlink(c)
                elif cname == "hardlink":
                    subj_files = _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=OLD_TS)
                    os.link(subj_files[1], os.path.join(tmp, "second-link.txt"))
                    want_kept = 1
                elif cname == "age_1d_minus_1s":
                    _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=int(NOW.timestamp()) - DAY + 1)
                elif cname == "age_1d_exact":
                    subj_files = _make_unit(agy, UUID_S, [f"file://{neutral_dir}"], ts=int(NOW.timestamp()) - DAY)
                    want_files.extend(subj_files)
                elif cname == "bound":
                    # Replace neutral unit with 3 sized units oldest-first: B1 (oldest), B2 (middle), B3 (newest).
                    for p in neutral_files:
                        os.unlink(p)
                    os.rmdir(os.path.dirname(neutral_files[1]))
                    b1_files = _make_unit(agy, UUID_B1, [f"file://{neutral_dir}"],
                                          ts=int(NOW.timestamp()) - 10 * DAY, body=b"a" * 100)
                    b2_files = _make_unit(agy, UUID_B2, [f"file://{neutral_dir}"],
                                          ts=int(NOW.timestamp()) - 9 * DAY, body=b"b" * 100)
                    b3_files = _make_unit(agy, UUID_B3, [f"file://{neutral_dir}"],
                                          ts=int(NOW.timestamp()) - 8 * DAY, body=b"c" * 100)
                    b1_bytes = sum(os.path.getsize(p) for p in b1_files)
                    b2_bytes = sum(os.path.getsize(p) for p in b2_files)
                    b3_bytes = sum(os.path.getsize(p) for p in b3_files)
                    bound_patch = (b1_bytes + 1, 10)
                    want_files = list(b1_files)
                    want_left = (2, b2_bytes + b3_bytes)

                with mock.patch.dict(os.environ, env, clear=True):
                    if bound_patch is not None:
                        with mock.patch.object(ap, "archive_bounds", return_value=bound_patch):
                            plan = ap.do_plan("agy-sessions", NOW)
                            rec = self._upload("agy-sessions")
                    else:
                        plan = ap.do_plan("agy-sessions", NOW)
                        rec = self._upload("agy-sessions")

                self.assertEqual(plan.get("kept_judged", 0), want_kept, (cname, plan))
                self.assertEqual(rec.get("kept_judged", 0), want_kept, (cname, rec))
                self.assertEqual((plan.get("left_sessions", 0), plan.get("left_bytes", 0)), want_left, (cname, plan))
                self.assertEqual((rec.get("left_sessions", 0), rec.get("left_bytes", 0)), want_left, (cname, rec))
                for k in ("kept_judged", "left_sessions", "left_bytes"):
                    if plan.get(k, 0) == 0:
                        self.assertNotIn(k, plan)
                    if rec.get(k, 0) == 0:
                        self.assertNotIn(k, rec)
                params = ap.archive_params_from_rec(rec, include_post_prune=True)
                for k in ("kept_judged", "left_sessions", "left_bytes"):
                    self.assertNotIn(k, params)

                zstd_bin = shutil.which("zstd") or os.path.join(tmp, "bin", "zstd")
                want_members = sorted(ap.rel(p) for p in want_files)
                got_members = self._read_stream_members(rem, rec, zstd_bin=zstd_bin)
                self.assertEqual(got_members, want_members, (cname, got_members, want_members))

                if later_go:
                    cleanup_later()
                    with mock.patch.dict(os.environ, env, clear=True):
                        plan2 = ap.do_plan("agy-sessions", NOW)
                        rec2 = self._upload("agy-sessions")
                    self.assertEqual(plan2.get("kept_judged", 0), 0, (cname, plan2))
                    self.assertEqual(plan2["sessions"], 1, (cname, plan2))
                    got2 = self._read_stream_members(rem, rec2, zstd_bin=zstd_bin)
                    self.assertEqual(got2, sorted(ap.rel(p) for p in subj_files), (cname, got2))

    # spec: specs/ap/archive.md#R63
    def test_verdict_direct_and_bounds_and_delta_before_judging(self):
        self.assertTrue(set(ALL_PROTECTED_WORDS).issubset(ap.PROTECTED_WORDS))
        self.assertEqual(ap.CLASSES["agy-sessions"]["days"], 1)
        self.assertEqual(ap.archive_bounds(), (1_000_000_000, 40_000))
        # Single unit larger than bound goes alone.
        taken, ls, lb = ap._cut_units([(300, 1, "a"), (50, 1, "b")], 100, 10)
        self.assertEqual(([u[2] for u in taken], ls, lb), (["a"], 1, 50))
        # File-count bound stops after reaching max_files.
        taken, ls, lb = ap._cut_units([(10, 5, "a"), (20, 5, "b"), (30, 1, "c")], 1000, 10)
        self.assertEqual(([u[2] for u in taken], ls, lb), (["a", "b"], 1, 30))

        with tempfile.TemporaryDirectory(prefix="ap-agy-dir-") as tmp:
            env, st, pr, agy, rem = self._make_env(tmp)
            neutral_dir = os.path.join(tmp, "n")
            os.makedirs(neutral_dir)
            files = _make_unit(agy, UUID_N, [f"file://{neutral_dir}"], ts=OLD_TS)
            rows = [{"path": ap.rel(p)} for p in files]
            units, bad = ap.agy_sessions_of(rows)
            self.assertEqual(bad, [])
            key, sid, db_rel, brain_dir, rs = units[0]

            with mock.patch.dict(os.environ, env, clear=True):
                # _agy_session_held MUST be called directly even with empty held list.
                with mock.patch.object(ap, "_agy_session_held", wraps=ap._agy_session_held) as spy:
                    self.assertEqual(ap.agy_unit_verdict(key, sid, db_rel, brain_dir, rs, (), set(), set(), {}), "go")
                    self.assertEqual(spy.call_count, 1)
                # Unreadable open_inos / active_ids -> reason, never "go".
                self.assertNotEqual(ap.agy_unit_verdict(key, sid, db_rel, brain_dir, rs, (), set(), None, {}), "go")
                self.assertNotEqual(ap.agy_unit_verdict(key, sid, db_rel, brain_dir, rs, (), None, set(), {}), "go")
                # Repo inside brain_dir -> reason, never "go".
                os.makedirs(os.path.join(brain_dir, "sub", ".git"))
                self.assertNotEqual(ap.agy_unit_verdict(key, sid, db_rel, brain_dir, rs, (), set(), set(), {}), "go")
                os.rmdir(os.path.join(brain_dir, "sub", ".git"))
                os.rmdir(os.path.join(brain_dir, "sub"))
                os.utime(brain_dir, (OLD_TS, OLD_TS))
                # Covered unit is excluded BEFORE judging.
                rec = self._upload("agy-sessions")
                self.assertEqual(rec["state"], "verified")
                with mock.patch.object(ap, "agy_unit_verdict", side_effect=AssertionError("must skip covered")):
                    plan = ap.do_plan("agy-sessions", NOW)
                    self.assertEqual(plan["sessions"], 0)
                    with self.assertRaises(ap.Stop) as ctx:
                        self._upload("agy-sessions")
                    self.assertEqual(ctx.exception.exit_code, 0)
                    self.assertEqual(ctx.exception.line.get("state"), "nothing_selected")
                    self.assertEqual(ctx.exception.line.get("reason"), "delta_empty")

    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R63
    def test_decode_file_uri_rejects_raw_hash_and_question(self):
        self.assertIsNone(ap._decode_file_uri("file:///w/plain#studio"))
        self.assertIsNone(ap._decode_file_uri("file:///w/plain#"))
        self.assertIsNone(ap._decode_file_uri("file:///w/plain?x=1"))
        self.assertIsNone(ap._decode_file_uri("file:///w/plain?"))
        self.assertEqual(ap._decode_file_uri("file:///w/plain%23studio"), "/w/plain#studio")
        self.assertEqual(ap._decode_file_uri("file:///w/plain%3Ffoo"), "/w/plain?foo")
        for bad_uri_suffix in ("#studio", "?a=1"):
            with self.subTest(bad_uri_suffix=bad_uri_suffix), tempfile.TemporaryDirectory(prefix="ap-agy-uri-") as tmp:
                env, st, pr, agy, rem = self._make_env(tmp)
                neutral = os.path.join(tmp, "neutral")
                os.makedirs(neutral, exist_ok=True)
                _make_unit(agy, UUID_S, [f"file://{neutral}{bad_uri_suffix}"], ts=OLD_TS)
                with mock.patch.dict(os.environ, env, clear=True):
                    plan = ap.do_plan("agy-sessions", NOW)
                self.assertEqual((plan["sessions"], plan.get("kept_judged", 0)), (0, 1), plan)

    # spec: specs/ap/archive.md#R60
    # spec: specs/ap/archive.md#R63
    def test_held_unit_paths_and_bound_stall(self):
        for cell in ("account_held", "conv_dir_held", "link_held", "held_would_fill_bound"):
            with self.subTest(cell=cell), tempfile.TemporaryDirectory(prefix="ap-agy-h2-") as tmp:
                env, st, pr, agy, rem = self._make_env(tmp)
                neutral = os.path.join(tmp, "neutral")
                os.makedirs(neutral, exist_ok=True)
                if cell == "account_held":
                    _make_unit(agy, UUID_N, [f"file://{neutral}"], ts=OLD_TS)
                    _set_held(st, [os.path.join(agy, "acct1")])
                    want_sess, want_kept, want_files = 0, 1, []
                elif cell == "conv_dir_held":
                    _, b_held = _unit_paths(agy, UUID_S)
                    _make_unit(agy, UUID_S, [f"file://{neutral}"], ts=OLD_TS)
                    ok_files = _make_unit(agy, UUID_N, [f"file://{neutral}"], ts=OLD_TS)
                    _set_held(st, [b_held])
                    want_sess, want_kept, want_files = 1, 1, ok_files
                elif cell == "link_held":
                    _, b_held = _unit_paths(agy, UUID_S)
                    _make_unit(agy, UUID_S, [f"file://{neutral}"], ts=OLD_TS)
                    ok_files = _make_unit(agy, UUID_N, [f"file://{neutral}"], ts=OLD_TS)
                    alias = os.path.join(tmp, "alias-held-conv")
                    os.symlink(b_held, alias)
                    _set_held(st, [alias])
                    want_sess, want_kept, want_files = 1, 1, ok_files
                else:
                    h_files = _make_unit(agy, UUID_B1, [f"file://{neutral}"],
                                         ts=int(NOW.timestamp()) - 10 * DAY, body=b"h" * 500)
                    _, h_brain = _unit_paths(agy, UUID_B1)
                    ok_files = _make_unit(agy, UUID_B2, [f"file://{neutral}"],
                                          ts=int(NOW.timestamp()) - 5 * DAY, body=b"o" * 10)
                    _set_held(st, [h_brain])
                    want_sess, want_kept, want_files = 1, 1, ok_files

                with mock.patch.dict(os.environ, env, clear=True):
                    if cell == "held_would_fill_bound":
                        max_b = sum(os.path.getsize(p) for p in h_files) - 1
                        with mock.patch.object(ap, "archive_bounds", return_value=(max_b, 10)):
                            plan = ap.do_plan("agy-sessions", NOW)
                            rec = self._upload("agy-sessions")
                    elif cell == "account_held":
                        plan = ap.do_plan("agy-sessions", NOW)
                        with self.assertRaises(ap.Stop) as ctx:
                            self._upload("agy-sessions")
                        self.assertEqual(ctx.exception.exit_code, 0)
                        rec = ctx.exception.line
                    else:
                        plan = ap.do_plan("agy-sessions", NOW)
                        rec = self._upload("agy-sessions")

                self.assertEqual(plan.get("sessions", 0), want_sess, (cell, plan))
                self.assertEqual(plan.get("kept_judged", 0), want_kept, (cell, plan))
                self.assertNotIn("kept_held", plan, (cell, plan))
                self.assertEqual(rec.get("sessions", 0), want_sess, (cell, rec))
                self.assertEqual(rec.get("kept_judged", 0), want_kept, (cell, rec))
                self.assertNotIn("kept_held", rec, (cell, rec))
                if want_files:
                    zstd_bin = shutil.which("zstd") or os.path.join(tmp, "bin", "zstd")
                    self.assertEqual(self._read_stream_members(rem, rec, zstd_bin=zstd_bin),
                                     sorted(ap.rel(p) for p in want_files), cell)

    # spec: specs/ap/archive.md#R63
    def test_repo_in_extra_brain_dir(self):
        with tempfile.TemporaryDirectory(prefix="ap-agy-bdir-") as tmp:
            env, st, pr, agy, rem = self._make_env(tmp)
            neutral = os.path.join(tmp, "neutral")
            os.makedirs(neutral, exist_ok=True)
            _make_unit(agy, UUID_S, [f"file://{neutral}"], ts=OLD_TS)
            _, brain_main = _unit_paths(agy, UUID_S)
            extra_brain = brain_main + ".extra"
            _write_ts(os.path.join(extra_brain, "note.txt"), b"x\n", OLD_TS)
            _make_git_repo(os.path.join(extra_brain, "repo"), "https://example.com/plain/r.git")
            for cur, dirs, fnames in os.walk(extra_brain):
                for n in fnames:
                    os.utime(os.path.join(cur, n), (OLD_TS, OLD_TS))
                for n in dirs:
                    os.utime(os.path.join(cur, n), (OLD_TS, OLD_TS))
            os.utime(extra_brain, (OLD_TS, OLD_TS))
            with mock.patch.dict(os.environ, env, clear=True):
                plan = ap.do_plan("agy-sessions", NOW)
            self.assertEqual((plan["sessions"], plan.get("kept_judged", 0)), (0, 1), plan)
            rows = [{"path": ap.rel(p)} for p in (
                _unit_paths(agy, UUID_S)[0], os.path.join(brain_main, "log.txt"), os.path.join(extra_brain, "note.txt")
            )]
            with mock.patch.dict(os.environ, env, clear=True):
                self.assertEqual(
                    ap.agy_unit_verdict(ap.rel(os.path.join(os.path.dirname(os.path.dirname(brain_main)), UUID_S)),
                                        UUID_S, ap.rel(_unit_paths(agy, UUID_S)[0]), brain_main, rows, (), set(), set(), {}),
                    "repo",
                )

    # spec: specs/ap/archive.md#R63
    def test_row_name_protected_and_bad_unit(self):
        self.assertFalse(ap._has_protected_word("schedule.md"))
        cells = (
            ("row_protected_file", "studio_plan.md", "protected_name", 1, False),
            ("row_protected_dir", os.path.join("edu", "lesson.md"), "protected_name", 1, False),
            ("row_harmless_substring", "schedule.md", "go", 0, True),
        )
        for cname, rel_sub, want_verdict, want_kept, want_sent in cells:
            with self.subTest(cell=cname), tempfile.TemporaryDirectory(prefix="ap-agy-name-") as tmp:
                env, st, pr, agy, rem = self._make_env(tmp)
                neutral = os.path.join(tmp, "neutral")
                os.makedirs(neutral, exist_ok=True)
                neutral_files = _make_unit(agy, UUID_N, [f"file://{neutral}"], ts=OLD_TS, body=b"n\n")
                subj_files = _make_unit(agy, UUID_S, [f"file://{neutral}"], ts=OLD_TS, body=b"s\n")
                db_s, brain_s = _unit_paths(agy, UUID_S)
                extra = _write_ts(os.path.join(brain_s, rel_sub), b"x\n", OLD_TS)
                cur = extra
                while cur != brain_s:
                    cur = os.path.dirname(cur)
                    os.utime(cur, (OLD_TS, OLD_TS))
                subj_files.append(extra)
                rows = [{"path": ap.rel(p)} for p in subj_files]
                units, bad = ap.agy_sessions_of(rows)
                self.assertEqual(bad, [], cname)
                key, sid, db_rel, brain_dir, rs = units[0]

                with mock.patch.dict(os.environ, env, clear=True):
                    if want_verdict != "go":
                        with mock.patch.object(ap, "_agy_session_held", side_effect=AssertionError("must not open")), \
                             mock.patch.object(ap, "_agy_db_uris", side_effect=AssertionError("must not open")), \
                             mock.patch.object(ap, "_open_abs_nofollow", side_effect=AssertionError("must not open")):
                            self.assertEqual(
                                ap.agy_unit_verdict(key, sid, db_rel, brain_dir, rs, (), set(), set(), {}),
                                want_verdict, cname,
                            )
                    else:
                        self.assertEqual(
                            ap.agy_unit_verdict(key, sid, db_rel, brain_dir, rs, (), set(), set(), {}),
                            want_verdict, cname,
                        )
                    plan = ap.do_plan("agy-sessions", NOW)
                    rec = self._upload("agy-sessions")

                self.assertEqual(plan.get("kept_judged", 0), want_kept, (cname, plan))
                self.assertEqual(rec.get("kept_judged", 0), want_kept, (cname, rec))
                want_files = neutral_files + (subj_files if want_sent else [])
                zstd_bin = shutil.which("zstd") or os.path.join(tmp, "bin", "zstd")
                self.assertEqual(
                    self._read_stream_members(rem, rec, zstd_bin=zstd_bin),
                    sorted(ap.rel(p) for p in want_files),
                    cname,
                )

        # Protected key and invalid row shapes are checked before anything is opened.
        with tempfile.TemporaryDirectory(prefix="ap-agy-name-k-") as tmp:
            env, st, pr, agy, rem = self._make_env(tmp)
            neutral = os.path.join(tmp, "neutral")
            os.makedirs(neutral, exist_ok=True)
            key_ok = ap.rel(os.path.join(agy, "acct1", ".gemini", "antigravity-cli", UUID_S))
            key_prot = ap.rel(os.path.join(agy, "acct-studio", ".gemini", "antigravity-cli", UUID_S))
            good_row = {"path": ap.rel(os.path.join(agy, "acct1", ".gemini", "antigravity-cli", "brain", UUID_S, "ok.md"))}
            prot_row = {"path": ap.rel(os.path.join(agy, "acct1", ".gemini", "antigravity-cli", "brain", UUID_S, "studio_plan.md"))}
            with mock.patch.dict(os.environ, env, clear=True), \
                 mock.patch.object(ap, "_agy_session_held", side_effect=AssertionError("must not open")), \
                 mock.patch.object(ap, "_agy_db_uris", side_effect=AssertionError("must not open")), \
                 mock.patch.object(ap, "_open_abs_nofollow", side_effect=AssertionError("must not open")):
                self.assertEqual(ap.agy_unit_verdict(key_prot, UUID_S, None, None, [good_row], (), set(), set(), {}),
                                 "protected_name")
                for bad_rows in ([{}], [{"path": ""}], [{"path": 123}], ["not-a-dict"], [prot_row, {}]):
                    self.assertEqual(ap.agy_unit_verdict(key_ok, UUID_S, None, None, bad_rows, (), set(), set(), {}),
                                     "bad_unit", bad_rows)

    # spec: specs/ap/archive.md#R63
    # spec: specs/ap/archive.md#R64
    def test_send_delete_shape_invariant_table(self):
        import socket
        import gzip
        shapes = (
            ("link_to_file", False),
            ("link_to_dir", False),
            ("broken_link", False),
            ("socket", False),
            ("pipe", False),
            ("empty_dir", True),
            ("second_dir_clean", True),
            ("second_dir_symlink", False),
            ("hard_link", False),
            ("unreadable_dir", False),
            ("held_empty_dir", False),
        )
        for cls in ("agy-sessions", "session-records"):
            for shape, want_go in shapes:
                with self.subTest(cls=cls, shape=shape), tempfile.TemporaryDirectory(prefix=f"ap-shp-{shape}-") as tmp:
                    env, st, pr, agy, rem = self._make_env(tmp)
                    neutral = os.path.join(tmp, "neutral")
                    os.makedirs(neutral, exist_ok=True)
                    claude_root = os.path.join(tmp, "claude")
                    env["AP_ARCHIVE_ROOTS"] = claude_root
                    ext_file = _write_ts(os.path.join(tmp, "ext.txt"), b"ext", OLD_TS)
                    ext_dir = os.path.join(tmp, "ext-dir")
                    os.makedirs(ext_dir, exist_ok=True)
                    sock = None
                    unreadable_path = None
                    held_list = ()
                    held_empty = None
                    if cls == "agy-sessions":
                        files = _make_unit(agy, UUID_S, [f"file://{neutral}"], ts=OLD_TS, body=b"ok\n")
                        last_f, unit_dir = _unit_paths(agy, UUID_S)
                    else:
                        pdir = os.path.join(claude_root, "projects", "-p")
                        last_f = _write_ts(os.path.join(pdir, "sess1.jsonl"), json.dumps({"cwd": neutral}).encode() + b"\n", OLD_TS)
                        unit_dir = os.path.join(pdir, "sess1")
                        f_ok = _write_ts(os.path.join(unit_dir, "log.txt"), b"ok\n", OLD_TS)
                        files = [last_f, f_ok]
                    if shape == "link_to_file":
                        os.symlink(ext_file, os.path.join(unit_dir, "lf"))
                    elif shape == "link_to_dir":
                        os.symlink(ext_dir, os.path.join(unit_dir, "ld"))
                    elif shape == "broken_link":
                        os.symlink(os.path.join(tmp, "nope"), os.path.join(unit_dir, "lb"))
                    elif shape == "socket":
                        sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                        old_cwd = os.getcwd()
                        try:
                            os.chdir(unit_dir)
                            sock.bind("s.sock")
                        finally:
                            os.chdir(old_cwd)
                        self.addCleanup(sock.close)
                    elif shape == "pipe":
                        os.mkfifo(os.path.join(unit_dir, "p.fifo"))
                    elif shape == "empty_dir":
                        ed = os.path.join(unit_dir, "empty-sub")
                        os.makedirs(ed)
                        os.utime(ed, (OLD_TS, OLD_TS))
                    elif shape == "second_dir_clean":
                        b2 = unit_dir + (".x" if cls == "agy-sessions" else "/sub")
                        f2 = _write_ts(os.path.join(b2, "n2.txt"), b"two\n", OLD_TS)
                        os.utime(b2, (OLD_TS, OLD_TS))
                        files.append(f2)
                    elif shape == "second_dir_symlink":
                        b2 = unit_dir + (".x" if cls == "agy-sessions" else "/sub")
                        f2 = _write_ts(os.path.join(b2, "n2.txt"), b"two\n", OLD_TS)
                        os.symlink(ext_file, os.path.join(b2, "ln"))
                        os.utime(b2, (OLD_TS, OLD_TS))
                        files.append(f2)
                    elif shape == "hard_link":
                        os.link(files[1], os.path.join(tmp, "hl.txt"))
                    elif shape == "unreadable_dir":
                        unreadable_path = os.path.join(unit_dir, "locked")
                        os.makedirs(unreadable_path)
                        os.utime(unreadable_path, (OLD_TS, OLD_TS))
                    elif shape == "held_empty_dir":
                        held_empty = os.path.join(unit_dir, "empty-sub")
                        os.makedirs(held_empty)
                        os.utime(held_empty, (OLD_TS, OLD_TS))
                        _set_held(st, [held_empty])
                        with mock.patch.dict(os.environ, env, clear=True):
                            held_list = ap.load_held_paths(ap.State())
                    os.utime(unit_dir, (OLD_TS, OLD_TS))

                    orig_lsdir = ap.lsdir
                    def fake_lsdir(p):
                        if unreadable_path and os.path.normpath(p) == os.path.normpath(unreadable_path):
                            return None
                        return orig_lsdir(p)

                    cutoff_ns = int(NOW.timestamp() - (1 if cls == "agy-sessions" else 3) * DAY) * 10**9
                    with mock.patch.dict(os.environ, env, clear=True):
                        pre_selected = ap.select_agy_sessions(cutoff_ns) if cls == "agy-sessions" else ap.select(cutoff_ns)
                    with mock.patch.dict(os.environ, env, clear=True), \
                         mock.patch.object(ap, "lsdir", side_effect=fake_lsdir):
                        selected = ap.select_agy_sessions(cutoff_ns) if cls == "agy-sessions" else ap.select(cutoff_ns)
                        filt = ap._filter_agy_units if cls == "agy-sessions" else ap._filter_session_units
                        go, _cov, kept, _ls, _lb = filt(selected, held_list, set(), {"parents": {}})
                        if shape == "unreadable_dir":
                            self.assertEqual(len(go), 0, f"{cls}/{shape}: must not be sent")
                            go2, _, kept2, _, _ = filt(pre_selected, held_list, set(), {"parents": {}})
                            self.assertEqual((len(go2), kept2), (0, 1), f"{cls}/{shape}: expected kept_judged")
                        elif want_go:
                            self.assertEqual((len(go), kept), (1, 0), f"{cls}/{shape}: expected sent")
                        else:
                            self.assertEqual((len(go), kept), (0, 1), f"{cls}/{shape}: expected kept_judged")

                        rows = []
                        for p in files:
                            mst = os.lstat(p)
                            with open(p, "rb") as f:
                                data = f.read()
                            rows.append({"path": ap.rel(p), "size": mst.st_size, "mtime_ns": mst.st_mtime_ns,
                                         "st_ino": mst.st_ino, "ctime_ns": mst.st_ctime_ns,
                                         "sha256": hashlib.sha256(data).hexdigest()})
                        rows.sort(key=lambda r: r["path"])
                        man_bytes = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
                        days = 1 if cls == "agy-sessions" else 3
                        rid = f"{cls}-older-{days}d-20261220T080000Z-12345678"
                        with gzip.open(os.path.join(st, f"{rid}.manifest.gz"), "wb") as gz:
                            gz.write(man_bytes)
                        os.chmod(os.path.join(st, f"{rid}.manifest.gz"), 0o600)
                        rec = {
                            "id": rid, "class": cls, "state": "restorable", "cutoff": "2026-12-19T08:00:00Z",
                            "sessions": 1, "files": len(rows), "bytes": sum(r["size"] for r in rows), "links_skipped": 0,
                            "remote": f"r:vps-{cls}-enc/{rid}.tar.zst.gpg", "remote_id": "id-1",
                            "md5": "0123456789abcdef0123456789abcdef", "remote_bytes": 100,
                            "sha256": hashlib.sha256(man_bytes).hexdigest(), "recipient_sha256": "deadbeef",
                        }
                        with open(os.path.join(st, "log.jsonl"), "w", encoding="utf-8") as f:
                            f.write(json.dumps(rec) + "\n")
                        os.chmod(os.path.join(st, "log.jsonl"), 0o600)
                        pol_obj = {
                            "id": {"object_type": "standing_prune_policy", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "p1"},
                            "head": 1,
                            "observations": [{"revision": 1, "fields": {
                                "policy_key": {"kind": "value", "value": "p1"},
                                "status": {"kind": "value", "value": "active"},
                                "mode": {"kind": "value", "value": "enforce"},
                                "verification_profile": {"kind": "value", "value": "v3_host_restore"},
                                "classes": {"kind": "value", "value": [cls]},
                                "expires_at": {"kind": "value", "value": "2027-01-20T08:00:00Z"},
                            }}],
                        }
                        def fake_env(args, body, role_env=None):
                            oid = body.get("id") or {}
                            if oid.get("object_type") == "standing_prune_policy":
                                return "ok", {"status": "ok", "schema": {"work": {"version": 62}}, "result": {"objects": [pol_obj]}}
                            return "ok", {"status": "ok", "schema": {"work": {"version": 62}}, "result": {"objects": [{"id": oid, "head": 1, "observations": [{"revision": 1, "fields": {"state": {"kind": "value", "value": "restorable"}}}]}]}}
                        saved_states = []
                        orig_lock = ap.State.lock
                        def track_lock(st_self): orig_lock(st_self); saved_states.append(st_self)
                        with mock.patch.object(ap, "ont_raw_envelope", side_effect=fake_env), \
                             mock.patch.object(ap, "ont_fn", return_value=("ok", "ok")), \
                             mock.patch.object(ap, "ont", return_value=("ok", {"outcome": "applied"})), \
                             mock.patch.object(ap, "list_remote", return_value=[{"Name": f"{rid}.tar.zst.gpg", "ID": "id-1", "Size": 100, "Hashes": {"md5": "0123456789abcdef0123456789abcdef"}}]), \
                             mock.patch.object(ap.State, "lock", track_lock):
                            try:
                                out = ap.do_prune_policy(rid, {"--policy": "p1", "--client": "c", "--agent": "a", "--session": "s"})
                            finally:
                                for s in saved_states: s.unlock()
                        if want_go:
                            self.assertEqual(out["deleted"], len(rows), f"{cls}/{shape}: sent unit was not deleted")
                            self.assertFalse(os.path.lexists(last_f), f"{cls}/{shape}: last file remained after prune")
                        else:
                            self.assertEqual(out["deleted"], 0, f"{cls}/{shape}: kept unit was deleted")
                            self.assertTrue(os.path.lexists(last_f), f"{cls}/{shape}: last file deleted on kept unit")
                        if shape == "held_empty_dir":
                            for p in files:
                                os.unlink(p)
                            with open(os.path.join(st, "log.jsonl"), "w", encoding="utf-8") as f:
                                f.write(json.dumps(rec) + "\n")
                            with mock.patch.object(ap, "ont_raw_envelope", side_effect=fake_env), \
                                 mock.patch.object(ap, "ont_fn", return_value=("ok", "ok")), \
                                 mock.patch.object(ap, "ont", return_value=("ok", {"outcome": "applied"})), \
                                 mock.patch.object(ap, "list_remote", return_value=[{"Name": f"{rid}.tar.zst.gpg", "ID": "id-1", "Size": 100, "Hashes": {"md5": "0123456789abcdef0123456789abcdef"}}]), \
                                 mock.patch.object(ap.State, "lock", track_lock):
                                try:
                                    out2 = ap.do_prune_policy(rid, {"--policy": "p1", "--client": "c", "--agent": "a", "--session": "s"})
                                finally:
                                    for s in saved_states: s.unlock()
                            self.assertEqual(out2["deleted"], 0, f"{cls}/{shape}: after manual delete")
                            self.assertTrue(os.path.isdir(held_empty), f"{cls}/{shape}: held empty dir was removed")


if __name__ == "__main__":
    unittest.main()
