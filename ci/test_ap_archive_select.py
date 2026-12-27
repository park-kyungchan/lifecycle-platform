#!/usr/bin/env python3
"""Tests for scripts/ap-archive selection ages, deliver-reviews-gt7d, bounds/cut, delta advance, and restore --path."""
import datetime
import gzip
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import subprocess
import tarfile
import tempfile
import unittest
from unittest import mock

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
TOOL = os.path.join(REPO, "scripts/ap-archive")


def load_ap_archive():
    loader = importlib.machinery.SourceFileLoader("ap_archive_select", TOOL)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


ap_archive = load_ap_archive()

NOW = datetime.datetime(2026, 12, 26, 7, 0, 0, tzinfo=datetime.timezone.utc)
NOW_TS = int(NOW.timestamp())
DAY = 86400


def write_at(path, data, mtime_s):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    os.utime(path, (mtime_s, mtime_s))
    return path


def snapshot_tree(root):
    out = {}
    for dp, dirs, files in os.walk(root):
        dirs.sort()
        for fn in sorted(files):
            p = os.path.join(dp, fn)
            st = os.lstat(p)
            with open(p, "rb") as f:
                out[p] = (st.st_size, st.st_mtime_ns, hashlib.sha256(f.read()).hexdigest())
    return out


def make_tar_bytes(manifest_bytes, files):
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w|", format=tarfile.PAX_FORMAT) as tf:
        ti = tarfile.TarInfo(ap_archive.MANIFEST_MEMBER)
        ti.size = len(manifest_bytes)
        ti.mode = 0o600
        tf.addfile(ti, io.BytesIO(manifest_bytes))
        for rpath, data, mtime_ns in files:
            ti = tarfile.TarInfo(rpath)
            ti.size = len(data)
            ti.mode = 0o600
            ti.mtime = mtime_ns / 1e9
            tf.addfile(ti, io.BytesIO(data))
    return buf.getvalue()


class ArchiveSelectTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = self.tmp.name
        self.state = os.path.join(self.base, "state")
        os.makedirs(self.state, mode=0o700)
        with open(os.path.join(self.state, "held-paths.json"), "w") as f:
            json.dump({"schema_version": 1, "held": []}, f)
        os.chmod(os.path.join(self.state, "held-paths.json"), 0o600)
        self.recip = os.path.join(self.base, "recipient.pub")
        with open(self.recip, "wb") as f:
            f.write(b"FAKE-RECIPIENT")
        self.cfg = os.path.join(self.base, "backup.json")
        with open(self.cfg, "w") as f:
            json.dump({"recipient": self.recip, "remote": "fake:enc"}, f)
        self.key = os.path.join(self.base, "key.asc")
        with open(self.key, "wb") as f:
            f.write(b"FAKE-KEY")
        self.proc = os.path.join(self.base, "proc")
        os.makedirs(self.proc)
        self.env = mock.patch.dict(os.environ, {
            "AP_BACKUP_CONFIG": self.cfg,
            "AP_ARCHIVE_STATE": self.state,
            "AP_ARCHIVE_PROC": self.proc,
            "AP_ARCHIVE_RECORD": "0",
        }, clear=False)
        self.env.start()
        for k in ("AP_ARCHIVE_MAX_BYTES", "AP_ARCHIVE_MAX_FILES", "AP_ARCHIVE_NOW"):
            os.environ.pop(k, None)

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def _make_fake_stream(self, remote_store):
        def fake_stream(manifest, rows, mtime, recipient, dest, **_kw):
            files = []
            for r in rows:
                with open("/" + r["path"], "rb") as f:
                    files.append((r["path"], f.read(), r["mtime_ns"]))
            blob = make_tar_bytes(manifest, files)
            remote_store[dest] = blob
            return True, hashlib.md5(blob).hexdigest(), len(blob), None

        def fake_list(remote, directory):
            prefix = f"{remote}:{directory}/"
            out = []
            for dest, blob in sorted(remote_store.items()):
                if dest.startswith(prefix):
                    name = dest[len(prefix):]
                    out.append({
                        "Name": name,
                        "Size": len(blob),
                        "ID": "id-" + name,
                        "Hashes": {"md5": hashlib.md5(blob).hexdigest()},
                    })
            return out

        def fake_read_back(rec, remote, key_file, consume, **_kw):
            blob = remote_store[rec["remote"]]
            return consume(io.BytesIO(blob))

        return fake_stream, fake_list, fake_read_back

    def _make_agy_db(self, path, uri, ts):
        import sqlite3
        os.makedirs(os.path.dirname(path), exist_ok=True)
        raw = f"file://{uri}".encode("utf-8")
        def _vi(n):
            o = bytearray()
            while n >= 0x80:
                o.append((n & 0x7f) | 0x80)
                n >>= 7
            o.append(n)
            return bytes(o)
        inner = b"\n" + _vi(len(raw)) + raw
        blob = b"\n" + _vi(len(inner) + 2) + inner + b"\x1a\x00"
        conn = sqlite3.connect(path)
        conn.execute("CREATE TABLE trajectory_metadata_blob (data BLOB)")
        conn.execute("INSERT INTO trajectory_metadata_blob (data) VALUES (?)", (blob,))
        conn.commit()
        conn.close()
        os.utime(path, (ts, ts))
        return path

    # spec: specs/ap/archive.md#R5
    # spec: specs/ap/archive.md#R40
    def test_class_ages_and_plan_cutoffs(self):
        self.assertEqual(ap_archive.CLASSES["session-records"]["days"], 3)
        self.assertEqual(ap_archive.CLASSES["agy-sessions"]["days"], 1)
        self.assertEqual(ap_archive.CLASSES["task-dirs"]["days"], 3)
        self.assertEqual(ap_archive.CLASSES["evals-gt7d"]["days"], 7)
        self.assertEqual(ap_archive.CLASSES["units-closed-gt7d"]["days"], 7)
        self.assertEqual(ap_archive.CLASSES["deliver-reviews-gt7d"]["days"], 7)

        neutral = os.path.join(self.base, "neutral-cwd")
        os.makedirs(neutral, exist_ok=True)
        jline = json.dumps({"cwd": neutral}).encode() + b"\n"

        sr_root = os.path.join(self.base, "sr")
        write_at(os.path.join(sr_root, "projects/p/old.jsonl"), jline, NOW_TS - 3 * DAY - 1)
        write_at(os.path.join(sr_root, "projects/p/edge.jsonl"), jline, NOW_TS - 3 * DAY)
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual(p["cutoff"], "2026-12-23T07:00:00Z")
        self.assertEqual(p["sessions"], 1)
        self.assertEqual(p["left_sessions"], 0)
        self.assertEqual(p["left_bytes"], 0)

        agy_root = os.path.join(self.base, "agy")
        sid_old = "11111111-1111-1111-1111-111111111111"
        sid_new = "22222222-2222-2222-2222-222222222222"
        self._make_agy_db(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/conversations/{sid_old}.db"), neutral, NOW_TS - 1 * DAY - 1)
        self._make_agy_db(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/conversations/{sid_new}.db"), neutral, NOW_TS - 1 * DAY + 10)
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_AGY_ACCOUNTS": agy_root}):
            pa = ap_archive.do_plan("agy-sessions", NOW)
        self.assertEqual(pa["cutoff"], "2026-12-25T07:00:00Z")
        self.assertEqual(pa["sessions"], 1)
        self.assertEqual(pa["files"], 1)

        td_root = os.path.join(self.base, "work")
        write_at(os.path.join(td_root, "old-task/f.txt"), b"ok", NOW_TS - 3 * DAY - 1)
        write_at(os.path.join(td_root, "fresh-task/f.txt"), b"no", NOW_TS - 2 * DAY - 10)
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_WORK": td_root}), \
             mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}):
            pt = ap_archive.do_plan("task-dirs", NOW)
        self.assertEqual(pt["cutoff"], "2026-12-23T07:00:00Z")
        self.assertEqual(pt["sessions"], 1)
        self.assertEqual(pt["files"], 1)
        self.assertEqual(pt["left_sessions"], 0)
        self.assertEqual(pt["left_bytes"], 0)

    # spec: specs/ap/archive.md#R5
    # spec: specs/ap/archive.md#R10
    def test_deliver_reviews_selection_and_upload_only(self):
        rev = os.path.join(self.base, "reviews")
        id_old = "act-rq-" + "a" * 32
        id_mixed = "act-rq-" + "b" * 32
        id_short = "act-rq-" + "c" * 31
        id_long = "act-rq-" + "d" * 33
        old_ts = NOW_TS - 8 * DAY
        new_ts = NOW_TS - 6 * DAY

        write_at(os.path.join(rev, f"{id_old}.md"), b"old-report", old_ts)
        write_at(os.path.join(rev, f"{id_old}.run.json"), b"{}", old_ts - DAY)
        write_at(os.path.join(rev, f"{id_mixed}.md"), b"mixed-old", old_ts)
        write_at(os.path.join(rev, f"{id_mixed}.run.json"), b"new", new_ts)
        write_at(os.path.join(rev, f"{id_short}.md"), b"short", old_ts)
        write_at(os.path.join(rev, f"{id_long}.md"), b"long", old_ts)
        write_at(os.path.join(rev, "notes.md"), b"other", old_ts)
        write_at(os.path.join(rev, f"kept/{id_old}.md"), b"kept-never", old_ts)
        write_at(os.path.join(rev, f"prompts/{id_old}.prompt.md"), b"prompt-never", old_ts)
        os.symlink(os.path.join(rev, f"{id_old}.md"), os.path.join(rev, "act-rq-" + "e" * 32 + ".md"))
        os.makedirs(os.path.join(rev, "act-rq-" + "f" * 32))
        write_at(os.path.join(rev, "act-rq-" + "f" * 32, "inside.md"), b"dir-never", old_ts)

        before = snapshot_tree(rev)
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_REVIEWS": rev}):
            p = ap_archive.do_plan("deliver-reviews-gt7d", NOW)
            sel = ap_archive.select_deliver_reviews_gt7d(int((NOW - datetime.timedelta(days=7)).timestamp()) * 10**9)
        self.assertEqual(p["cutoff"], "2026-12-19T07:00:00Z")
        self.assertEqual(p["sessions"], 1)
        self.assertEqual(p["files"], 2)
        self.assertEqual(p["bytes"], len(b"old-report") + len(b"{}"))
        self.assertEqual([os.path.basename(fp) for fp, _ in sel[0][0]], [f"{id_old}.md", f"{id_old}.run.json"])
        self.assertEqual(snapshot_tree(rev), before)

        # Stays upload_only for prune under an owner's word.
        rid = "deliver-reviews-gt7d-older-7d-20261226T070000Z-12345678"
        man = b""
        sha = hashlib.sha256(man).hexdigest()
        with gzip.open(os.path.join(self.state, f"{rid}.manifest.gz"), "wb") as gz:
            gz.write(man)
        with open(os.path.join(self.state, "log.jsonl"), "w") as f:
            f.write(ap_archive.dumps({"id": rid, "class": "deliver-reviews-gt7d", "state": "restorable", "sha256": sha}) + "\n")
        with mock.patch.object(ap_archive, "ont_read") as m_ont:
            with self.assertRaises(ap_archive.Stop) as ctx:
                ap_archive.do_prune(rid, {"--owner-word": "w", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(ctx.exception.exit_code, 2)
        self.assertEqual(ctx.exception.code, "upload_only_class")
        self.assertEqual(m_ont.call_count, 0)

    # spec: specs/ap/archive.md#R10
    # spec: specs/ap/archive.md#R13
    def test_bounds_edges_oldest_first_and_single_oversized_unit(self):
        sr_root = os.path.join(self.base, "sr-bound")
        neutral = os.path.join(self.base, "n")
        os.makedirs(neutral, exist_ok=True)
        jline = json.dumps({"cwd": neutral}).encode() + b"\n"
        jlen = len(jline)
        # Three sessions: oldest jlen bytes (1 file), middle jlen+5 bytes (2 files), newest jlen bytes (1 file).
        write_at(os.path.join(sr_root, "projects/p/u1.jsonl"), jline, NOW_TS - 10 * DAY)
        write_at(os.path.join(sr_root, "projects/p/u2.jsonl"), jline, NOW_TS - 8 * DAY)
        write_at(os.path.join(sr_root, "projects/p/u2/extra.txt"), b"c" * 5, NOW_TS - 7 * DAY)
        write_at(os.path.join(sr_root, "projects/p/u3.jsonl"), jline, NOW_TS - 5 * DAY)
        b1, b2, b3 = jlen, jlen + 5, jlen

        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": str(b1 + b2), "AP_ARCHIVE_MAX_FILES": "10"}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual((p["sessions"], p["files"], p["bytes"], p["left_sessions"], p["left_bytes"]), (2, 3, b1 + b2, 1, b3))

        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": str(b1 + b2 - 1), "AP_ARCHIVE_MAX_FILES": "10"}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual((p["sessions"], p["files"], p["bytes"], p["left_sessions"], p["left_bytes"]), (1, 1, b1, 2, b2 + b3))

        # File bound edges: 3 fits u1+u2; 2 takes only u1.
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": "1000", "AP_ARCHIVE_MAX_FILES": "3"}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual((p["sessions"], p["files"], p["bytes"], p["left_sessions"], p["left_bytes"]), (2, 3, b1 + b2, 1, b3))

        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": "1000", "AP_ARCHIVE_MAX_FILES": "2"}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual((p["sessions"], p["files"], p["bytes"], p["left_sessions"], p["left_bytes"]), (1, 1, b1, 2, b2 + b3))

        # Single unit over bytes bound or files bound makes an archive of its own.
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": "4", "AP_ARCHIVE_MAX_FILES": "10"}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual((p["sessions"], p["files"], p["bytes"], p["left_sessions"], p["left_bytes"]), (1, 1, b1, 2, b2 + b3))

        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": "1000", "AP_ARCHIVE_MAX_FILES": "1"}):
            p = ap_archive.do_plan("session-records", NOW)
        self.assertEqual((p["sessions"], p["files"], p["bytes"], p["left_sessions"], p["left_bytes"]), (1, 1, b1, 2, b2 + b3))

        # Invalid bound env refused usage.
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": "0"}):
            with self.assertRaises(ap_archive.Stop) as ctx:
                ap_archive.do_plan("session-records", NOW)
        self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "usage"))

    # spec: specs/ap/archive.md#R13
    # spec: specs/ap/archive.md#R43
    def test_repeated_uploads_advance_past_bound_and_end_without_deleting_sources(self):
        sr_root = os.path.join(self.base, "sr-loop")
        neutral = os.path.join(self.base, "n-loop")
        os.makedirs(neutral, exist_ok=True)
        j1 = json.dumps({"cwd": neutral, "n": "1"}).encode() + b"\n"
        j2 = json.dumps({"cwd": neutral, "n": "222"}).encode() + b"\n"
        j3 = json.dumps({"cwd": neutral, "n": "3"}).encode() + b"\n"
        write_at(os.path.join(sr_root, "projects/p/u1.jsonl"), j1, NOW_TS - 10 * DAY)
        write_at(os.path.join(sr_root, "projects/p/u2.jsonl"), j2, NOW_TS - 8 * DAY)
        write_at(os.path.join(sr_root, "projects/p/u3.jsonl"), j3, NOW_TS - 6 * DAY)
        before = snapshot_tree(sr_root)

        remote_store = {}
        fake_stream, fake_list, _ = self._make_fake_stream(remote_store)
        results = []
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_ROOTS": sr_root, "AP_ARCHIVE_MAX_BYTES": str(len(j1)), "AP_ARCHIVE_MAX_FILES": "10"}), \
             mock.patch.object(ap_archive.State, "lock", return_value=None), \
             mock.patch.object(ap_archive, "stream", side_effect=fake_stream), \
             mock.patch.object(ap_archive, "list_remote", side_effect=fake_list):
            for step in range(5):
                now_step = NOW + datetime.timedelta(minutes=step)
                try:
                    results.append(ap_archive.do_upload("session-records", now_step))
                except ap_archive.Stop as s:
                    self.assertEqual(s.exit_code, 0)
                    results.append(s.line)
                    break

        self.assertEqual(len(results), 4)
        self.assertEqual([r["bytes"] for r in results[:3]], [len(j1), len(j2), len(j3)])
        self.assertEqual([r["sessions"] for r in results[:3]], [1, 1, 1])
        self.assertEqual(results[1]["excluded_covered"], 1)
        self.assertEqual(results[2]["excluded_covered"], 2)
        self.assertEqual(results[3], {"state": "nothing_selected", "reason": "delta_empty", "excluded_covered": 3})
        self.assertEqual(snapshot_tree(sr_root), before)

    # spec: specs/ap/archive.md#R1
    # spec: specs/ap/archive.md#R22
    def test_restore_path_prefix_gemini_component_and_traversal(self):
        agy_root = os.path.join(self.base, "agy-restore")
        neutral = os.path.join(self.base, "n-agy")
        os.makedirs(neutral, exist_ok=True)
        sid1 = "11111111-1111-1111-1111-111111111111"
        sid2 = "22222222-2222-2222-2222-222222222222"
        f1a = write_at(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/brain/{sid1}/task.md"), b"conv1-task", NOW_TS - 5 * DAY)
        f1b = write_at(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/brain/{sid1}/sub/out.txt"), b"conv1-out", NOW_TS - 5 * DAY)
        f1c = self._make_agy_db(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/conversations/{sid1}.db"), neutral, NOW_TS - 5 * DAY)
        write_at(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/brain/{sid2}/task.md"), b"conv2-task", NOW_TS - 5 * DAY)
        self._make_agy_db(os.path.join(agy_root, f"acct/.gemini/antigravity-cli/conversations/{sid2}.db"), neutral, NOW_TS - 5 * DAY)
        for d in (
            os.path.join(agy_root, f"acct/.gemini/antigravity-cli/brain/{sid1}/sub"),
            os.path.join(agy_root, f"acct/.gemini/antigravity-cli/brain/{sid1}"),
            os.path.join(agy_root, f"acct/.gemini/antigravity-cli/brain/{sid2}"),
        ):
            os.utime(d, (NOW_TS - 5 * DAY, NOW_TS - 5 * DAY))

        remote_store = {}
        fake_stream, fake_list, fake_read_back = self._make_fake_stream(remote_store)
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_AGY_ACCOUNTS": agy_root}), \
             mock.patch.object(ap_archive.State, "lock", return_value=None), \
             mock.patch.object(ap_archive, "stream", side_effect=fake_stream), \
             mock.patch.object(ap_archive, "list_remote", side_effect=fake_list):
            rec = ap_archive.do_upload("agy-sessions", NOW)
        rid = rec["id"]

        with mock.patch.object(ap_archive.State, "lock", return_value=None):
            # 1. Partial component prefix and traversal prefixes are refused path_unknown before download.
            bad_prefixes = [
                f"{agy_root}/acct/.gemini/antigravity-cli/brain/{sid1[:-1]}",
                f"{agy_root}/acct/.gemini/antigravity-cli/brain/{sid1[:8]}",
                "../",
                f"/{agy_root.lstrip('/')}/acct/../acct/.gemini/antigravity-cli/brain/{sid1}",
                ".",
                "/",
            ]
            for idx, bad_p in enumerate(bad_prefixes):
                into = os.path.join(self.base, f"into-bad-{idx}")
                os.makedirs(into)
                with mock.patch.object(ap_archive, "read_back") as m_rb:
                    with self.assertRaises(ap_archive.Stop) as ctx:
                        ap_archive.do_restore(rid, into, self.key, prefix=bad_p)
                self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (2, "path_unknown"), bad_p)
                self.assertEqual(m_rb.call_count, 0, bad_p)

            # 2. Restore one Gemini conversation brain directory with leading slash and without.
            for label, prefix in [
                ("with-slash", f"{agy_root}/acct/.gemini/antigravity-cli/brain/{sid1}"),
                ("no-slash", ap_archive.rel(f"{agy_root}/acct/.gemini/antigravity-cli/brain/{sid1}") + "/"),
            ]:
                into = os.path.join(self.base, f"into-{label}")
                os.makedirs(into)
                with mock.patch.object(ap_archive, "read_back", side_effect=fake_read_back):
                    out = ap_archive.do_restore(rid, into, self.key, prefix=prefix)
                self.assertEqual(out["files"], 2)
                self.assertEqual(out["bytes"], len(b"conv1-task") + len(b"conv1-out"))
                restored = sorted(snapshot_tree(into).keys())
                self.assertEqual(restored, [
                    os.path.join(into, ap_archive.rel(f1b)),
                    os.path.join(into, ap_archive.rel(f1a)),
                ])
                with open(os.path.join(into, ap_archive.rel(f1a)), "rb") as f:
                    self.assertEqual(f.read(), b"conv1-task")

            # 3. Restore single conversation .pb file.
            into_pb = os.path.join(self.base, "into-pb")
            os.makedirs(into_pb)
            with mock.patch.object(ap_archive, "read_back", side_effect=fake_read_back):
                out = ap_archive.do_restore(rid, into_pb, self.key, prefix=f1c)
            self.assertEqual((out["files"], out["bytes"]), (1, os.lstat(f1c).st_size))

            # 4. Restore without --path returns all 5 files as before.
            into_all = os.path.join(self.base, "into-all")
            os.makedirs(into_all)
            with mock.patch.object(ap_archive, "read_back", side_effect=fake_read_back):
                out = ap_archive.do_restore(rid, into_all, self.key)
            self.assertEqual(out["files"], 5)

            # 5. Tampered member under --path fails restore_mismatch.
            tampered = dict(remote_store)
            tampered[rec["remote"]] = tampered[rec["remote"]].replace(b"conv1-task", b"CORRUPTED!")
            _, _, fake_read_tampered = self._make_fake_stream(tampered)
            into_tampered = os.path.join(self.base, "into-tampered")
            os.makedirs(into_tampered)
            with mock.patch.object(ap_archive, "read_back", side_effect=fake_read_tampered):
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.do_restore(rid, into_tampered, self.key, prefix=f1a)
            self.assertEqual((ctx.exception.exit_code, ctx.exception.code), (3, "restore_mismatch"))

        # 6. parse_args accepts optional --path and rejects malformed forms.
        self.assertEqual(
            ap_archive.parse_args(["restore", rid, "--into", into_all, "--key-file", self.key, "--path", f1a]),
            ("restore", rid, {"--into": into_all, "--key-file": self.key, "--path": f1a}),
        )
        self.assertIsNone(ap_archive.parse_args(["restore", rid, "--into", into_all, "--key-file", self.key, "--path"]))
        self.assertIsNone(ap_archive.parse_args(["restore", rid, "--into", into_all, "--key-file", self.key, "--path", "a", "--path", "b"]))

    # spec: specs/ap/archive.md#R5
    def test_evals_gt7d_excludes_cases_and_host_cases(self):
        ev = os.path.join(self.base, "evals")
        old_ts = NOW_TS - 8 * DAY
        write_at(os.path.join(ev, "lead", "cases", "a.json"), b"case", old_ts)
        write_at(os.path.join(ev, "lead", "cases", "sub", "b.json"), b"case2", old_ts)
        write_at(os.path.join(ev, "lead", "host-cases.json"), b"hc", old_ts)
        write_at(os.path.join(ev, "lead", "host-cases-extra", "c.json"), b"hc2", old_ts)
        write_at(os.path.join(ev, "lead", "gate-mol-1", "g.json"), b"gm", old_ts)
        run_f = write_at(os.path.join(ev, "lead", "run-1", "r.txt"), b"ok", old_ts)
        store_f = write_at(os.path.join(ev, "lead", "run-1", "out.store", "s.txt"), b"st", old_ts)
        old_f = write_at(os.path.join(ev, "lead", "cases-old", "old.txt"), b"co", old_ts)
        for dp, dirs, _ in os.walk(ev, topdown=False):
            os.utime(dp, (old_ts, old_ts))
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_EVALS": ev}):
            sel = ap_archive.select_evals_gt7d(int((NOW - datetime.timedelta(days=7)).timestamp()) * 10**9)
        picked = {p for files, _ in sel for p, _ in files}
        self.assertEqual(picked, {run_f, store_f, old_f})


if __name__ == "__main__":
    unittest.main()
