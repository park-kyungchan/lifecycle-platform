#!/usr/bin/env python3
"""scripts/ap-archive: request ids stay unique within 64 bytes, and use_word fails closed on an unread state."""
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import shutil
import tempfile
import unittest
from unittest import mock

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load_script(name, rel):
    path = os.path.join(REPO, rel)
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


ap_archive = load_script("ap_archive", "scripts/ap-archive")


class ArchiveRecordTest(unittest.TestCase):
    def test_all_8_record_request_ids_unique_and_bounded(self):
        states = ["uploading", "abandoned", "uploaded", "verified", "restorable", "planned", "pruned", "closed"]
        rid = "session-records-older-14d-20261219T144415Z-58daa2d2"
        ids = [ap_archive._bounded_req_id("ar-", rid, f"-{st}") for st in states]
        self.assertEqual(len(set(ids)), len(states))
        self.assertTrue(all(len(x) <= 64 for x in ids))

    def test_use_word_fails_closed_when_schema_or_state_unreadable(self):
        rec = {
            "id": "session-records-older-14d-20261219T144415Z-58daa2d2",
            "class": "session-records",
            "client": "ap-archive",
            "agent": "ap-archive",
            "owner_word": {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "w-1"},
        }
        state = mock.MagicMock()
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_RECORD": "1"}, clear=False):
            os.environ.pop("AP_ARCHIVE_WORK56", None)
            with mock.patch.object(ap_archive, "live_archive_state", return_value=(None, None, False)):
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1")
                self.assertEqual(ctx.exception.code, "word_use_refused")
            with mock.patch.object(ap_archive, "live_archive_state", return_value=("closed", 56, False)) as m_probe_closed:
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1")
                self.assertEqual(ctx.exception.code, "word_use_refused")
                self.assertEqual(m_probe_closed.call_count, 1)
            with mock.patch.object(ap_archive, "live_archive_state", return_value=(None, 56, False)) as m_probe:
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1")
                self.assertEqual(ctx.exception.code, "word_use_refused")
                self.assertEqual(m_probe.call_count, 1)
            with mock.patch.object(ap_archive, "live_archive_state", return_value=(None, 56, False)):
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1", schema_ver=56)
                self.assertEqual(ctx.exception.code, "word_use_refused")


class ArchiveProtectTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.mkdtemp(prefix="ap-archive-protect-test-")
        self.work = os.path.join(self.tmp, "work")
        self.claude = os.path.join(self.tmp, "claude")
        self.home_sub = os.path.join(self.claude, "homes", "h1")
        os.makedirs(self.work)
        os.makedirs(self.claude)
        os.makedirs(self.home_sub)
        self.env_patch = mock.patch.dict(
            os.environ,
            {"AP_ARCHIVE_WORK": self.work, "AP_ARCHIVE_ROOTS": f"{self.claude}:{self.home_sub}"},
            clear=False,
        )
        self.env_patch.start()

    def tearDown(self):
        self.env_patch.stop()
        shutil.rmtree(self.tmp, ignore_errors=True)

    def _write(self, path, text):
        os.makedirs(os.path.dirname(path), exist_ok=True)
        with open(path, "w", encoding="utf-8") as f:
            f.write(text)
        return path

    def test_task_dir_protection_and_neighbours(self):
        # Protected under AP_ARCHIVE_WORK and default /root/workspace/work.
        for p in (
            os.path.join(self.work, "edu-x"),
            os.path.join(self.work, "edu-x", "sub", "f.txt"),
            os.path.join(self.work, "edu-lessons", "keep.txt"),
            os.path.join(self.work, "phone-y"),
            os.path.join(self.work, "phone-y", "wt", "a.txt"),
            "/root/workspace/work/edu-x/a.txt",
            "/root/workspace/work/phone-y/b.txt",
        ):
            self.assertTrue(ap_archive.is_protected_path(p), p)
        # Neighbours not protected (including a task dir containing projects/).
        for p in (
            os.path.join(self.work, "education-x"),
            os.path.join(self.work, "education-x", "f.txt"),
            os.path.join(self.work, "telephone-y"),
            os.path.join(self.work, "telephone-y", "f.txt"),
            os.path.join(self.work, "ws-edu-notes"),
            os.path.join(self.work, "ws-edu-notes", "projects", "myapp", "notes.jsonl"),
            os.path.join(self.work, "ws-phone-notes", "f.txt"),
            "/root/workspace/work/education-x/a.txt",
            "/root/workspace/work/telephone-y/b.txt",
            "/root/workspace/work/ws-edu-notes/c.txt",
        ):
            self.assertFalse(ap_archive.is_protected_path(p), p)

    def test_claude_session_name_cwd_and_unreadable(self):
        # Protected by project directory name across roots and homes.
        for proj in (
            "-root-workspace-work-edu-x",
            "-root-workspace-work-phone-y",
            "-root-workspace-platforms-academy-platform",
            "-root-workspace-platforms-phone-harness-workspace",
            "-root-workspace-work-ws-a-wt-academy-platform",
            "-root-workspace-work-ws-a-wt-academy-platform-fix",
            "-root-workspace-work-ws-a-wt-phone-harness-workspace-fix",
        ):
            self.assertTrue(ap_archive.is_protected_path(os.path.join(self.claude, "projects", proj, "s.jsonl")), proj)
            self.assertTrue(ap_archive.is_protected_path(os.path.join(self.home_sub, "projects", proj, "s.jsonl")), proj)
        self.assertTrue(
            ap_archive.is_protected_path("/root/.claude/homes/acct1/projects/-root-workspace-work-edu-x/s.jsonl")
        )
        # Neighbours not protected by name (still require readable unprotected cwd).
        for proj in (
            "-root-workspace-work-education-x",
            "-root-workspace-work-telephone-y",
            "-root-workspace-work-ws-edu-notes",
        ):
            p = self._write(os.path.join(self.claude, "projects", proj, "s.jsonl"), '{"cwd":"/root/workspace/work/education-x"}\n')
            self.assertFalse(ap_archive.is_protected_path(p), proj)
        # Name does not settle it; first cwd settles it (including for session subdir files).
        prot_cwd = self._write(
            os.path.join(self.claude, "projects", "-tmp-ambig-p", "s1.jsonl"),
            '{"type":"summary"}\n{"cwd":"/root/workspace/work/edu-x"}\n',
        )
        prot_sub = self._write(
            os.path.join(self.claude, "projects", "-tmp-ambig-p", "s1", "sub", "a.txt"),
            "sub",
        )
        self.assertTrue(ap_archive.is_protected_path(prot_cwd))
        self.assertTrue(ap_archive.is_protected_path(prot_sub))

        prot_plat = self._write(
            os.path.join(self.claude, "projects", "-tmp-ambig-pl", "s2.jsonl"),
            '{"cwd":"/root/workspace/work/ws-a/wt/phone-harness-workspace"}\n',
        )
        self.assertTrue(ap_archive.is_protected_path(prot_plat))

        ok_cwd = self._write(
            os.path.join(self.claude, "projects", "-tmp-ambig-ok", "s3.jsonl"),
            '{"cwd":"/root/workspace/work/education-x"}\n',
        )
        ok_sub = self._write(
            os.path.join(self.claude, "projects", "-tmp-ambig-ok", "s3", "sub", "b.txt"),
            "sub",
        )
        self.assertFalse(ap_archive.is_protected_path(ok_cwd))
        self.assertFalse(ap_archive.is_protected_path(ok_sub))

        # Neighbour platform name settled by cwd.
        ok_plat = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-platforms-academy-platforms", "s4.jsonl"),
            '{"cwd":"/root/workspace/platforms/academy-platforms"}\n',
        )
        self.assertFalse(ap_archive.is_protected_path(ok_plat))

        # Neither name nor cwd can be read -> protected (fail closed).
        no_cwd = self._write(
            os.path.join(self.claude, "projects", "-tmp-unreadable", "s5.jsonl"),
            '{"s":5}\n',
        )
        no_cwd_ws_a = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "s5b.jsonl"),
            '{"s":5}\n',
        )
        bad_json = self._write(
            os.path.join(self.claude, "projects", "unknown-proj", "s6.jsonl"),
            '{not-json\n',
        )
        bad_cwd_line = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "s6b.jsonl"),
            '{"cwd":"/root/workspace/work/ws-a"}\n{"cwd":"/broken\n',
        )
        missing_file = os.path.join(self.claude, "projects", "-tmp-missing", "s7.jsonl")
        sym_target = self._write(os.path.join(self.tmp, "target.jsonl"), '{"cwd":"/tmp/ok"}\n')
        sym_jsonl = os.path.join(self.claude, "projects", "-tmp-sym", "s8.jsonl")
        os.makedirs(os.path.dirname(sym_jsonl), exist_ok=True)
        os.symlink(sym_target, sym_jsonl)
        for p in (no_cwd, no_cwd_ws_a, bad_json, bad_cwd_line, missing_file, sym_jsonl):
            self.assertTrue(ap_archive.is_protected_path(p), p)

        # Second cwd protected even when first cwd and project name are safe.
        second_cwd = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "s9.jsonl"),
            '{"cwd":"/root/workspace/work/ws-a"}\n{"cwd":"/root/workspace/work/edu-x"}\n',
        )
        self.assertTrue(ap_archive.is_protected_path(second_cwd))

        # Subagent file alone names phone-y -> whole session protected.
        sub_only = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "s10.jsonl"),
            '{"cwd":"/root/workspace/work/ws-a"}\n',
        )
        sub_agent = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "s10", "subagents", "agent-1.jsonl"),
            '{"cwd":"/root/workspace/work/phone-y"}\n',
        )
        self.assertTrue(ap_archive.is_protected_path(sub_only))
        self.assertTrue(ap_archive.is_protected_path(sub_agent))

        # 20 MB session file with protected cwd in the very last line -> protected.
        big_p = os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "s20mb.jsonl")
        os.makedirs(os.path.dirname(big_p), exist_ok=True)
        pad = b'{"type":"msg","text":"' + (b"x" * 1000) + b'"}\n'
        with open(big_p, "wb") as f:
            f.write(b'{"cwd":"/root/workspace/work/ws-a"}\n')
            written = 0
            while written < 20 * 1024 * 1024:
                f.write(pad)
                written += len(pad)
            f.write(b'{"cwd":"/root/workspace/work/ws-a/wt/academy-platform-hw"}\n')
        self.assertTrue(ap_archive.is_protected_path(big_p))

    def test_agy_conversations_always_protected(self):
        for p in (
            "/root/.agy-accounts/acct-a/.gemini/antigravity-cli/brain/11111111-1111-1111-1111-111111111111/log.txt",
            "/root/.agy-accounts/acct-a/.gemini/antigravity-cli/conversations/11111111-1111-1111-1111-111111111111.db",
            "/root/.agy-accounts/acct-a/.gemini/antigravity-cli/conversations/11111111-1111-1111-1111-111111111111.pb",
        ):
            self.assertTrue(ap_archive.is_protected_path(p), p)

    def test_prune_session_keeps_protected_whole_and_counts_kept_protected(self):
        ok_p = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-edu-notes", "ok.jsonl"),
            '{"cwd":"/root/workspace/work/ws-edu-notes"}\n',
        )
        pr_p = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-edu-x", "pr.jsonl"),
            '{"cwd":"/root/workspace/work/edu-x"}\n',
        )
        pr_sub = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-edu-x", "pr", "a.txt"),
            "keep",
        )
        rows = []
        for p in (ok_p, pr_p, pr_sub):
            st = os.lstat(p)
            with open(p, "rb") as f:
                digest = hashlib.sha256(f.read()).hexdigest()
            rows.append({
                "path": ap_archive.rel(p), "size": st.st_size, "mtime_ns": st.st_mtime_ns,
                "sha256": digest,
            })
        counts = {
            "deleted": 0, "kept_changed": 0, "kept_open": 0, "kept_with_session": 0,
            "kept_protected": 0, "already_absent": 0, "bytes_freed": 0,
        }
        with mock.patch.object(ap_archive, "open_inodes", return_value=set()):
            for key, rs in ap_archive.sessions_of(rows):
                ap_archive.prune_session(key, rs, counts)
        self.assertFalse(os.path.exists(ok_p))
        self.assertTrue(os.path.exists(pr_p))
        self.assertTrue(os.path.exists(pr_sub))
        self.assertEqual(counts["deleted"], 1)
        self.assertEqual(counts["kept_protected"], 2)

    def test_select_task_dirs_keeps_edu_and_phone_skips_edu_lessons(self):
        for name in ("edu-lessons", "edu-x", "phone-y", "education-x", "telephone-y", "ws-edu-notes"):
            p = self._write(os.path.join(self.work, name, "a.txt"), "data")
            os.utime(p, (1000, 1000))
        with (
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=[]),
            mock.patch.object(ap_archive, "git_worktree_safe", return_value=True),
        ):
            selected, _ = ap_archive.select_task_dirs(2_000_000_000_000)
        names = sorted(os.path.basename(os.path.dirname(files[0][0])) for files, _ in selected)
        self.assertEqual(names, ["edu-x", "education-x", "phone-y", "telephone-y", "ws-edu-notes"])

    def _row(self, p):
        st = os.lstat(p)
        with open(p, "rb") as f:
            digest = hashlib.sha256(f.read()).hexdigest()
        return {"path": ap_archive.rel(p), "size": st.st_size, "mtime_ns": st.st_mtime_ns, "sha256": digest}

    def _make_restorable_task_dirs(self, state_dir, rid, files):
        os.makedirs(state_dir, mode=0o700, exist_ok=True)
        rows = sorted([self._row(p) for p in files], key=lambda r: r["path"])
        data = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        sha = hashlib.sha256(data).hexdigest()
        with open(os.path.join(state_dir, rid + ".manifest.gz"), "wb") as f:
            f.write(gzip.compress(data, mtime=0))
        rec = {
            "id": rid, "class": "task-dirs", "cutoff": "2026-12-04T00:00:00Z", "work_root": self.work,
            "sessions": 1, "files": len(rows), "bytes": sum(r["size"] for r in rows), "links_skipped": 0,
            "remote": f"r:vps-task-dirs-enc/{rid}.tar.zst.gpg", "remote_id": "x", "md5": "0",
            "remote_bytes": 1, "sha256": sha, "recipient_sha256": "0", "state": "restorable",
        }
        with open(os.path.join(state_dir, "log.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")

    def _run_do_prune(self, state_dir, rid):
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://t", "account": "root"}, "native_key": "w-1"}
        fields = {"status": "granted", "act_class": "deletion", "target": f"ap-archive:task-dirs:{rid}"}
        with (
            mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": state_dir}, clear=False),
            mock.patch.object(ap_archive, "find_word", return_value=(word_id, fields, 55)),
            mock.patch.object(ap_archive, "ont_read", return_value={"valid": True}),
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=set()),
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive, "git_worktree_safe", return_value=True),
            mock.patch.object(ap_archive, "use_word", side_effect=lambda _s, rec, _sess, schema_ver=0: rec),
        ):
            return ap_archive.do_prune(rid, {"--owner-word": "w-1", "--client": "c", "--agent": "a", "--session": "s"})

    def test_task_dir_nested_protected_kept_whole_and_neighbours_go(self):
        # Kept whole: ws-acad (wt/academy-platform/x), ws-eduold (wt/education-platform-old/x), top-level academy-platform.
        # Goes: ws-life (wt/lifecycle-platform), ws-academy-notes, my-academy-platformer.
        p_acad_prot = self._write(os.path.join(self.work, "ws-acad", "wt", "academy-platform", "x"), "a")
        p_acad_neigh = self._write(os.path.join(self.work, "ws-acad", "other.txt"), "o")
        p_eduold_prot = self._write(os.path.join(self.work, "ws-eduold", "wt", "education-platform-old", "x"), "e")
        p_eduold_neigh = self._write(os.path.join(self.work, "ws-eduold", "other.txt"), "o")
        p_top_acad = self._write(os.path.join(self.work, "academy-platform", "f.txt"), "t")
        p_life = self._write(os.path.join(self.work, "ws-life", "wt", "lifecycle-platform", "x"), "l")
        p_notes = self._write(os.path.join(self.work, "ws-academy-notes", "x"), "n")
        p_plat = self._write(os.path.join(self.work, "my-academy-platformer", "x"), "m")
        all_files = [p_acad_prot, p_acad_neigh, p_eduold_prot, p_eduold_neigh, p_top_acad, p_life, p_notes, p_plat]
        # Disk-walk-only case: empty academy-platform dir not in manifest keeps ws-diskwalk whole.
        os.makedirs(os.path.join(self.work, "ws-diskwalk", "wt", "academy-platform"), exist_ok=True)
        p_diskwalk = self._write(os.path.join(self.work, "ws-diskwalk", "keep.txt"), "k")
        all_files.append(p_diskwalk)
        state_dir = os.path.join(self.tmp, "state-td")
        rid = "task-dirs-older-7d-20261211T000000Z-11111111"
        self._make_restorable_task_dirs(state_dir, rid, all_files)
        out = self._run_do_prune(state_dir, rid)
        self.assertEqual(out["deleted"], 3)
        self.assertEqual(out["kept_protected"], 6)
        for kept in (p_acad_prot, p_acad_neigh, p_eduold_prot, p_eduold_neigh, p_top_acad, p_diskwalk):
            self.assertTrue(os.path.exists(kept), kept)
        for gone in (p_life, p_notes, p_plat):
            self.assertFalse(os.path.exists(gone), gone)

    def test_rebuildable_per_candidate_plan_and_older_planned_prune(self):
        # Same task dir ws-mix holds wt/academy-platform/node_modules (kept) and wt/other/node_modules (goes).
        p_prot = self._write(os.path.join(self.work, "ws-mix", "wt", "academy-platform", "node_modules", "a.js"), "a")
        p_ok = self._write(os.path.join(self.work, "ws-mix", "wt", "other", "node_modules", "b.js"), "b")
        os.utime(p_prot, (1000, 1000))
        os.utime(p_ok, (1000, 1000))
        with (
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=set()),
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive, "git_dir_ignored_or_outside", return_value=True),
        ):
            selected, _ = ap_archive.select_rebuildable(2_000_000_000_000)
        self.assertEqual([item["dir"] for item in selected], [ap_archive.rel(os.path.join(self.work, "ws-mix", "wt", "other", "node_modules"))])

        # Older planned record containing BOTH dirs is not refused; protected dir is kept and counted in kept_protected.
        state_dir = os.path.join(self.tmp, "state-rb")
        os.makedirs(state_dir, mode=0o700, exist_ok=True)
        block = os.path.join(self.tmp, "build.lock")
        open(block, "wb").close()
        rid = "rebuildable-older-3d-20261211T000000Z-22222222"
        d_prot = ap_archive.rel(os.path.join(self.work, "ws-mix", "wt", "academy-platform", "node_modules"))
        d_ok = ap_archive.rel(os.path.join(self.work, "ws-mix", "wt", "other", "node_modules"))
        rows = sorted([
            dict(self._row(p_prot), sha256=""),
            dict(self._row(p_ok), sha256=""),
        ], key=lambda r: r["path"])
        data = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        sha = hashlib.sha256(data).hexdigest()
        with open(os.path.join(state_dir, rid + ".manifest.gz"), "wb") as f:
            f.write(gzip.compress(data, mtime=0))
        rec = {
            "id": rid, "class": "rebuildable", "cutoff": "2026-12-08T00:00:00Z", "work_root": self.work,
            "dirs": [d_prot, d_ok], "count": 2, "files": 2, "bytes": sum(r["size"] for r in rows),
            "links_skipped": 0, "unresolved_holds": [], "sha256": sha, "state": "planned",
        }
        with open(os.path.join(state_dir, "log.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://t", "account": "root"}, "native_key": "w-rb"}
        fields = {"status": "granted", "act_class": "deletion", "target": f"ap-archive:rebuildable:{rid}"}
        with (
            mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": state_dir, "AP_BUILD_LOCK": block}, clear=False),
            mock.patch.object(ap_archive, "find_word", return_value=(word_id, fields, 55)),
            mock.patch.object(ap_archive, "ont_read", return_value={"valid": True}),
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=set()),
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive, "git_dir_ignored_or_outside", return_value=True),
            mock.patch.object(ap_archive, "use_word", side_effect=lambda _s, r, _sess, schema_ver=0: r),
        ):
            out = ap_archive.do_prune_rebuildable(rid, {"--owner-word": "w-rb", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(out["deleted"], 1)
        self.assertEqual(out["kept_protected"], 1)
        self.assertTrue(os.path.exists(p_prot))
        self.assertFalse(os.path.exists(p_ok))

    def test_record_growing_between_judgement_and_delete_is_rejudged(self):
        s_p = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "grow.jsonl"),
            '{"cwd":"/root/workspace/work/ws-a"}\n',
        )
        s_sub = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "grow", "a.txt"),
            "sub",
        )
        rows = [self._row(s_sub), self._row(s_p)]
        counts = {
            "deleted": 0, "kept_changed": 0, "kept_open": 0, "kept_with_session": 0,
            "kept_protected": 0, "already_absent": 0, "bytes_freed": 0,
        }
        calls = {"open_inodes": 0}

        def fake_open_inodes():
            calls["open_inodes"] += 1
            if calls["open_inodes"] == 2:
                # Directly before the first delete (after seen): append protected cwd to grow.jsonl.
                with open(s_p, "a", encoding="utf-8") as f:
                    f.write('{"cwd":"/root/workspace/work/edu-secret"}\n')
            return set()

        with mock.patch.object(ap_archive, "open_inodes", side_effect=fake_open_inodes):
            ap_archive.prune_session(ap_archive.rel(s_p[:-len(".jsonl")]), rows, counts)
        self.assertEqual(counts["deleted"], 0)
        self.assertEqual(counts["kept_protected"], 2)
        self.assertTrue(os.path.exists(s_p))
        self.assertTrue(os.path.exists(s_sub))

    def test_unchanged_session_is_judged_once_not_reread_at_delete(self):
        s_p = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "once.jsonl"),
            '{"cwd":"/root/workspace/work/ws-a"}\n',
        )
        s_sub = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-a", "once", "a.txt"),
            "sub",
        )
        rows = [self._row(s_sub), self._row(s_p)]
        counts = {
            "deleted": 0, "kept_changed": 0, "kept_open": 0, "kept_with_session": 0,
            "kept_protected": 0, "already_absent": 0, "bytes_freed": 0,
        }
        orig_scan = ap_archive._scan_cwd_file
        with (
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive, "_scan_cwd_file", side_effect=orig_scan) as m_scan,
        ):
            ap_archive.prune_session(ap_archive.rel(s_p[:-len(".jsonl")]), rows, counts)
        self.assertEqual(m_scan.call_count, 1)
        self.assertEqual(counts["deleted"], 2)


if __name__ == "__main__":
    unittest.main()
