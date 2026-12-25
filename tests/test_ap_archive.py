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
        # Protected top-level names under AP_ARCHIVE_WORK and default /root/workspace/work (word rule).
        for name in (
            "edu-x", "edu-lessons", "phone-y", "ws-edu-notes", "acad-review",
            "education-x", "external-phone-harness", "my-academy-platformer",
            "EDU.x", "Phone_y", "ACAD-z", "-home-x-edu-lessons", "home-x-phone-mirror",
        ):
            self.assertTrue(ap_archive.is_protected_path(os.path.join(self.work, name)), name)
            self.assertTrue(ap_archive.is_protected_path(os.path.join(self.work, name, "sub", "f.txt")), name)
            self.assertTrue(ap_archive.is_protected_path(f"/root/workspace/work/{name}/a.txt"), name)
        # Neighbours not protected (including a task dir containing projects/).
        for name in ("telephone-y", "academyish", "reeducate", "headphones"):
            self.assertFalse(ap_archive.is_protected_path(os.path.join(self.work, name)), name)
            self.assertFalse(ap_archive.is_protected_path(os.path.join(self.work, name, "f.txt")), name)
            self.assertFalse(ap_archive.is_protected_path(f"/root/workspace/work/{name}/a.txt"), name)
        self.assertFalse(
            ap_archive.is_protected_path(os.path.join(self.work, "telephone-y", "projects", "myapp", "notes.jsonl"))
        )
        # Folders below the top of a task directory are NOT judged by the word rule (only by repo/protected repo names).
        for sub in ("edu-sub", "phone_dir", "acad.tmp", "education", "ws-edu-notes"):
            self.assertFalse(ap_archive.is_protected_path(os.path.join(self.work, "ws-plain", sub, "f.txt")), sub)
        self.assertTrue(ap_archive.is_protected_path(os.path.join(self.work, "ws-plain", "wt", "academy-platform", "f.txt")))

    def test_claude_session_name_cwd_and_unreadable(self):
        # Protected by project directory name across roots and homes (word rule + /root/workspace/private).
        for proj in (
            "-root-workspace-work-edu-x",
            "-root-workspace-work-phone-y",
            "-root-workspace-work-ws-edu-notes",
            "-root-workspace-work-acad-review",
            "-root-workspace-work-education-x",
            "-home-x-edu-lessons",
            "-tmp-external-phone-harness",
            "-home-x-phone-mirror",
            "-root-workspace-platforms-academy-platform",
            "-root-workspace-platforms-phone-harness-workspace",
            "-root-workspace-work-ws-a-wt-academy-platform",
            "-root-workspace-work-ws-a-wt-academy-platform-fix",
            "-root-workspace-work-ws-a-wt-phone-harness-workspace-fix",
            "-root-workspace-private",
            "-root-workspace-private-notes",
        ):
            self.assertTrue(ap_archive.is_protected_path(os.path.join(self.claude, "projects", proj, "s.jsonl")), proj)
            self.assertTrue(ap_archive.is_protected_path(os.path.join(self.home_sub, "projects", proj, "s.jsonl")), proj)
        self.assertTrue(
            ap_archive.is_protected_path("/root/.claude/homes/acct1/projects/-root-workspace-work-edu-x/s.jsonl")
        )
        # Neighbours not protected by name (still require readable unprotected cwd).
        for proj in (
            "-root-workspace-work-telephone-y",
            "-root-workspace-work-academyish",
            "-root-workspace-work-reeducate",
            "-root-workspace-work-headphones",
            "-root-workspace-privateish",
        ):
            p = self._write(os.path.join(self.claude, "projects", proj, "s.jsonl"), '{"cwd":"/root/workspace/work/telephone-y"}\n')
            self.assertFalse(ap_archive.is_protected_path(p), proj)
        # Kept and not-kept names as cwd (including /root/workspace/private).
        for i, cwd in enumerate((
            "/tmp/ws-edu-notes",
            "/tmp/acad-review",
            "/tmp/education-x",
            "/home/x/edu-lessons",
            "/tmp/external-phone-harness",
            "/home/x/phone-mirror",
            "/tmp/MY.ACAD_dir",
            "/root/workspace/private",
            "/root/workspace/private/notes",
        )):
            p = self._write(
                os.path.join(self.claude, "projects", "-tmp-cwd-prot", f"p{i}.jsonl"),
                json.dumps({"cwd": cwd}) + "\n",
            )
            self.assertTrue(ap_archive.is_protected_path(p), cwd)
        for i, cwd in enumerate((
            "/tmp/telephone-y",
            "/tmp/academyish",
            "/tmp/reeducate",
            "/tmp/headphones",
            "/root/workspace/privateish",
        )):
            p = self._write(
                os.path.join(self.claude, "projects", "-tmp-cwd-ok", f"o{i}.jsonl"),
                json.dumps({"cwd": cwd}) + "\n",
            )
            self.assertFalse(ap_archive.is_protected_path(p), cwd)
        # Name does not settle it; cwd settles it (including for session subdir files).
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
            '{"cwd":"/root/workspace/work/telephone-y"}\n',
        )
        ok_sub = self._write(
            os.path.join(self.claude, "projects", "-tmp-ambig-ok", "s3", "sub", "b.txt"),
            "sub",
        )
        self.assertFalse(ap_archive.is_protected_path(ok_cwd))
        self.assertFalse(ap_archive.is_protected_path(ok_sub))

        # Neighbour platform name settled by cwd.
        ok_plat = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-platforms-academyish-platforms", "s4.jsonl"),
            '{"cwd":"/root/workspace/platforms/academyish-platforms"}\n',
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
            os.path.join(self.claude, "projects", "-root-workspace-work-telephone-y", "ok.jsonl"),
            '{"cwd":"/root/workspace/work/telephone-y"}\n',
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
        # Kept whole: ws-acad (wt/academy-platform/x), ws-eduold (wt/education-platform-old/x),
        # top-level academy-platform, ws-academy-notes, my-academy-platformer.
        # Goes: ws-life (wt/lifecycle-platform), ws-plain (with non-repo edu-sub below top).
        p_acad_prot = self._write(os.path.join(self.work, "ws-acad", "wt", "academy-platform", "x"), "a")
        p_acad_neigh = self._write(os.path.join(self.work, "ws-acad", "other.txt"), "o")
        p_eduold_prot = self._write(os.path.join(self.work, "ws-eduold", "wt", "education-platform-old", "x"), "e")
        p_eduold_neigh = self._write(os.path.join(self.work, "ws-eduold", "other.txt"), "o")
        p_top_acad = self._write(os.path.join(self.work, "academy-platform", "f.txt"), "t")
        p_life = self._write(os.path.join(self.work, "ws-life", "wt", "lifecycle-platform", "x"), "l")
        p_sub_word = self._write(os.path.join(self.work, "ws-plain", "edu-sub", "x"), "p")
        p_notes = self._write(os.path.join(self.work, "ws-academy-notes", "x"), "n")
        p_plat = self._write(os.path.join(self.work, "my-academy-platformer", "x"), "m")
        all_files = [p_acad_prot, p_acad_neigh, p_eduold_prot, p_eduold_neigh, p_top_acad, p_life, p_sub_word, p_notes, p_plat]
        # Disk-walk-only case: empty academy-platform dir not in manifest keeps ws-diskwalk whole.
        os.makedirs(os.path.join(self.work, "ws-diskwalk", "wt", "academy-platform"), exist_ok=True)
        p_diskwalk = self._write(os.path.join(self.work, "ws-diskwalk", "keep.txt"), "k")
        all_files.append(p_diskwalk)
        state_dir = os.path.join(self.tmp, "state-td")
        rid = "task-dirs-older-7d-20261211T000000Z-11111111"
        self._make_restorable_task_dirs(state_dir, rid, all_files)
        out = self._run_do_prune(state_dir, rid)
        self.assertEqual(out["deleted"], 2)
        self.assertEqual(out["kept_protected"], 8)
        for kept in (p_acad_prot, p_acad_neigh, p_eduold_prot, p_eduold_neigh, p_top_acad, p_notes, p_plat, p_diskwalk):
            self.assertTrue(os.path.exists(kept), kept)
        for gone in (p_life, p_sub_word):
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
            mock.patch.object(ap_archive, "git_dir_ignored", return_value=True),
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
            mock.patch.object(ap_archive, "git_dir_ignored", return_value=True),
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

    def _make_git_dir(self, git_dir, config_text):
        os.makedirs(git_dir, exist_ok=True)
        with open(os.path.join(git_dir, "config"), "w", encoding="utf-8") as f:
            f.write(config_text)
        return git_dir

    def _make_worktree(self, wt_dir, common_git_dir, wt_name, use_commondir=True, relative=False):
        os.makedirs(wt_dir, exist_ok=True)
        wt_gitdir = os.path.join(common_git_dir, "worktrees", wt_name)
        os.makedirs(wt_gitdir, exist_ok=True)
        if use_commondir:
            with open(os.path.join(wt_gitdir, "commondir"), "w", encoding="utf-8") as f:
                f.write("../..\n")
        target = os.path.relpath(wt_gitdir, wt_dir) if relative else wt_gitdir
        with open(os.path.join(wt_dir, ".git"), "w", encoding="utf-8") as f:
            f.write(f"gitdir: {target}\n")
        return wt_gitdir

    def test_upload_selection_unchanged_for_wt_academy_platform(self):
        # Task dir with wt/academy-platform is selected with all its files (plan/upload unchanged),
        # and kept whole at prune.
        p_ap = self._write(os.path.join(self.work, "ws-with-ap", "wt", "academy-platform", "a.txt"), "ap")
        p_other = self._write(os.path.join(self.work, "ws-with-ap", "notes.txt"), "notes")
        for p in (p_ap, p_other):
            os.utime(p, (1000, 1000))
        with (
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=[]),
            mock.patch.object(ap_archive, "git_worktree_safe", return_value=True),
        ):
            selected, _ = ap_archive.select_task_dirs(2_000_000_000_000)
        self.assertEqual(len(selected), 1)
        self.assertEqual(sorted(p for p, _ in selected[0][0]), sorted([p_ap, p_other]))

        # Session with subdir named academy-platform is also still selected by session_files.
        s_p = self._write(os.path.join(self.claude, "projects", "-tmp-ok", "s.jsonl"), '{"cwd":"/tmp/ok"}\n')
        s_sub = self._write(os.path.join(self.claude, "projects", "-tmp-ok", "s", "academy-platform", "x.txt"), "x")
        os.utime(s_p, (1000, 1000))
        os.utime(s_sub, (1000, 1000))
        with os.scandir(os.path.dirname(s_p)) as it:
            entry = next(e for e in it if e.name == "s.jsonl")
        got = ap_archive.session_files(entry, os.path.join(os.path.dirname(s_p), "s"), 2_000_000_000_000)
        self.assertIsNotNone(got)
        self.assertEqual(sorted(p for p, _ in got[0]), sorted([s_p, s_sub]))

        # And prune keeps ws-with-ap whole.
        state_dir = os.path.join(self.tmp, "state-ap-td")
        rid = "task-dirs-older-7d-20261211T000000Z-33333333"
        self._make_restorable_task_dirs(state_dir, rid, [p_ap, p_other])
        out = self._run_do_prune(state_dir, rid)
        self.assertEqual(out["deleted"], 0)
        self.assertEqual(out["kept_protected"], 2)
        self.assertTrue(os.path.exists(p_ap))
        self.assertTrue(os.path.exists(p_other))

    def test_repo_based_protection_for_task_dirs(self):
        platforms = os.path.join(self.tmp, "platforms")
        ap_git = self._make_git_dir(
            os.path.join(platforms, "academy-platform", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/other-name.git\n',
        )
        lp_git = self._make_git_dir(
            os.path.join(platforms, "lifecycle-platform", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/lifecycle-platform.git\n',
        )

        # Kept: worktree wt/light-job pointing to platforms/academy-platform/.git/worktrees/light-job (no commondir).
        self._make_worktree(os.path.join(self.work, "td-light", "wt", "light-job"), ap_git, "light-job", use_commondir=False)
        p_light = self._write(os.path.join(self.work, "td-light", "wt", "light-job", "src.py"), "l")
        p_light_n = self._write(os.path.join(self.work, "td-light", "notes.txt"), "n")

        # Kept: clone wt/copy with .git directory and ssh remote of phone-harness-workspace.
        self._make_git_dir(
            os.path.join(self.work, "td-ssh", "wt", "copy", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = git@github.com:org/phone-harness-workspace.git\n',
        )
        p_ssh = self._write(os.path.join(self.work, "td-ssh", "wt", "copy", "a.txt"), "s")

        # Kept: clone with https remote of education-platform.git (second remote).
        self._make_git_dir(
            os.path.join(self.work, "td-https", "wt", "educlone", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/lifecycle-platform.git\n'
            '[remote "upstream"]\n\turl = https://github.com/org/education-platform.git\n',
        )
        p_https = self._write(os.path.join(self.work, "td-https", "wt", "educlone", "b.txt"), "h")

        # Kept: clone with local path remote ending in academy-platform.
        self._make_git_dir(
            os.path.join(self.work, "td-local", "wt", "loc", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = /srv/git/academy-platform\n',
        )
        p_local = self._write(os.path.join(self.work, "td-local", "wt", "loc", "c.txt"), "loc")

        # Kept: dangling gitdir.
        p_dang = self._write(os.path.join(self.work, "td-dangling", "wt", "d", "a.txt"), "d")
        self._write(os.path.join(self.work, "td-dangling", "wt", "d", ".git"), "gitdir: /nonexistent/gitdir/x\n")

        # Kept: .git is a symlink.
        p_sym = self._write(os.path.join(self.work, "td-sym", "wt", "s", "a.txt"), "sym")
        os.symlink(lp_git, os.path.join(self.work, "td-sym", "wt", "s", ".git"))

        # Kept: empty .git config.
        self._make_git_dir(os.path.join(self.work, "td-emptycfg", "wt", "bad", ".git"), "")
        p_emptycfg = self._write(os.path.join(self.work, "td-emptycfg", "wt", "bad", "a.txt"), "b")

        # Kept: remote named my-academy-platformer (word academy).
        self._make_git_dir(
            os.path.join(self.work, "td-near", "wt", "n", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/my-academy-platformer.git\n',
        )
        p_near = self._write(os.path.join(self.work, "td-near", "wt", "n", "a.txt"), "near")

        # Goes: worktree of lifecycle-platform named wt/x (with commondir and relative gitdir).
        self._make_worktree(os.path.join(self.work, "td-lp", "wt", "x"), lp_git, "x", use_commondir=True, relative=True)
        p_lp = self._write(os.path.join(self.work, "td-lp", "wt", "x", "a.txt"), "lp")

        # Goes: remote named telephone-y.
        self._make_git_dir(
            os.path.join(self.work, "td-tel", "wt", "t", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/telephone-y.git\n',
        )
        p_tel = self._write(os.path.join(self.work, "td-tel", "wt", "t", "a.txt"), "tel")

        all_files = [p_light, p_light_n, p_ssh, p_https, p_local, p_dang, p_sym, p_emptycfg, p_near, p_lp, p_tel]
        state_dir = os.path.join(self.tmp, "state-repo-td")
        rid = "task-dirs-older-7d-20261211T000000Z-44444444"
        self._make_restorable_task_dirs(state_dir, rid, all_files)
        with mock.patch.object(ap_archive.subprocess, "run", side_effect=AssertionError("must not start git")):
            out = self._run_do_prune(state_dir, rid)
        self.assertEqual(out["deleted"], 2)
        self.assertEqual(out["kept_protected"], 9)
        for kept in (p_light, p_light_n, p_ssh, p_https, p_local, p_dang, p_sym, p_emptycfg, p_near):
            self.assertTrue(os.path.exists(kept), kept)
        for gone in (p_lp, p_tel):
            self.assertFalse(os.path.exists(gone), gone)

    def test_rebuildable_and_session_cwd_repo_protection(self):
        platforms = os.path.join(self.tmp, "platforms")
        ap_git = self._make_git_dir(
            os.path.join(platforms, "academy-platform", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/other.git\n',
        )
        lp_git = self._make_git_dir(
            os.path.join(platforms, "lifecycle-platform", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/lifecycle-platform.git\n',
        )
        wt_light = os.path.join(self.work, "ws-repo", "wt", "light-job")
        wt_x = os.path.join(self.work, "ws-repo", "wt", "x")
        self._make_worktree(wt_light, ap_git, "light-job-rb", use_commondir=False)
        self._make_worktree(wt_x, lp_git, "x-rb", use_commondir=True)
        os.makedirs(os.path.join(wt_light, "src"), exist_ok=True)
        os.makedirs(os.path.join(wt_x, "src"), exist_ok=True)

        # node_modules in wt/light-job kept; node_modules in wt/x selected and pruned.
        p_nm_light = self._write(os.path.join(wt_light, "node_modules", "a.js"), "a")
        p_nm_x = self._write(os.path.join(wt_x, "node_modules", "b.js"), "b")
        os.utime(p_nm_light, (1000, 1000))
        os.utime(p_nm_x, (1000, 1000))
        with (
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=set()),
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive, "git_dir_ignored", return_value=True),
        ):
            selected, _ = ap_archive.select_rebuildable(2_000_000_000_000)
        self.assertEqual([item["dir"] for item in selected], [ap_archive.rel(os.path.join(wt_x, "node_modules"))])

        state_dir = os.path.join(self.tmp, "state-repo-rb")
        os.makedirs(state_dir, mode=0o700, exist_ok=True)
        block = os.path.join(self.tmp, "build-repo.lock")
        open(block, "wb").close()
        rid = "rebuildable-older-3d-20261211T000000Z-55555555"
        d_light = ap_archive.rel(os.path.join(wt_light, "node_modules"))
        d_x = ap_archive.rel(os.path.join(wt_x, "node_modules"))
        rows = sorted([dict(self._row(p_nm_light), sha256=""), dict(self._row(p_nm_x), sha256="")], key=lambda r: r["path"])
        data = "".join(json.dumps(r, separators=(",", ":")) + "\n" for r in rows).encode()
        sha = hashlib.sha256(data).hexdigest()
        with open(os.path.join(state_dir, rid + ".manifest.gz"), "wb") as f:
            f.write(gzip.compress(data, mtime=0))
        rec = {
            "id": rid, "class": "rebuildable", "cutoff": "2026-12-08T00:00:00Z", "work_root": self.work,
            "dirs": [d_light, d_x], "count": 2, "files": 2, "bytes": sum(r["size"] for r in rows),
            "links_skipped": 0, "unresolved_holds": [], "sha256": sha, "state": "planned",
        }
        with open(os.path.join(state_dir, "log.jsonl"), "a", encoding="utf-8") as f:
            f.write(json.dumps(rec, separators=(",", ":")) + "\n")
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://t", "account": "root"}, "native_key": "w-rb2"}
        fields = {"status": "granted", "act_class": "deletion", "target": f"ap-archive:rebuildable:{rid}"}
        with (
            mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": state_dir, "AP_BUILD_LOCK": block}, clear=False),
            mock.patch.object(ap_archive, "find_word", return_value=(word_id, fields, 55)),
            mock.patch.object(ap_archive, "ont_read", return_value={"valid": True}),
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=set()),
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive, "git_dir_ignored", return_value=True),
            mock.patch.object(ap_archive, "use_word", side_effect=lambda _s, r, _sess, schema_ver=0: r),
        ):
            out = ap_archive.do_prune_rebuildable(rid, {"--owner-word": "w-rb2", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(out["deleted"], 1)
        self.assertEqual(out["kept_protected"], 1)
        self.assertTrue(os.path.exists(p_nm_light))
        self.assertFalse(os.path.exists(p_nm_x))

        # Session cwd in wt/light-job/src kept; session cwd in wt/x goes; nonexistent cwd judged by name alone.
        s_light = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-repo", "sl.jsonl"),
            json.dumps({"cwd": os.path.join(wt_light, "src")}) + "\n",
        )
        s_x = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-repo", "sx.jsonl"),
            json.dumps({"cwd": wt_x}) + "\n",
        )
        s_gone_ok = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-gone", "sgok.jsonl"),
            json.dumps({"cwd": os.path.join(self.work, "ws-gone", "sub")}) + "\n",
        )
        s_gone_prot = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-gone", "sgprot.jsonl"),
            json.dumps({"cwd": os.path.join(self.work, "edu-gone", "sub")}) + "\n",
        )
        s_rows = [self._row(p) for p in (s_light, s_x, s_gone_ok, s_gone_prot)]
        counts = {
            "deleted": 0, "kept_changed": 0, "kept_open": 0, "kept_with_session": 0,
            "kept_protected": 0, "already_absent": 0, "bytes_freed": 0,
        }
        with (
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
            mock.patch.object(ap_archive.subprocess, "run", side_effect=AssertionError("must not start git")),
        ):
            for key, rs in ap_archive.sessions_of(s_rows):
                ap_archive.prune_session(key, rs, counts)
        self.assertEqual(counts["deleted"], 2)
        self.assertEqual(counts["kept_protected"], 2)
        self.assertTrue(os.path.exists(s_light))
        self.assertFalse(os.path.exists(s_x))
        self.assertFalse(os.path.exists(s_gone_ok))
        self.assertTrue(os.path.exists(s_gone_prot))

    def test_repo_config_change_invalidates_cache(self):
        cfg_dir = self._make_git_dir(
            os.path.join(self.work, "ws-cache", "wt", "r", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/lifecycle-platform.git\n',
        )
        s_p = self._write(
            os.path.join(self.claude, "projects", "-root-workspace-work-ws-cache", "sc.jsonl"),
            json.dumps({"cwd": os.path.join(self.work, "ws-cache", "wt", "r")}) + "\n",
        )
        self.assertFalse(ap_archive.is_protected_path(s_p))
        with open(os.path.join(cfg_dir, "config"), "w", encoding="utf-8") as f:
            f.write('[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/academy-platform.git\n')
        self.assertTrue(ap_archive.is_protected_path(s_p))

    def test_cwd_below_platforms_or_projects_checks_repo(self):
        fake_platforms = os.path.join(self.tmp, "fake-platforms")
        self._make_git_dir(
            os.path.join(fake_platforms, "innocent-name", ".git"),
            '[core]\n\tbare = false\n[remote "origin"]\n\turl = ssh://git@github.com/org/phone-harness-workspace.git\n',
        )
        cwd = os.path.join(fake_platforms, "innocent-name", "sub")
        os.makedirs(cwd, exist_ok=True)
        with mock.patch.object(ap_archive, "DEFAULT_PLATFORMS", fake_platforms):
            self.assertTrue(ap_archive._is_protected_cwd(cwd))

    def _judge_cfg(self, name, raw_bytes):
        gdir = os.path.join(self.tmp, "cfg-cases", name, ".git")
        os.makedirs(gdir, exist_ok=True)
        if raw_bytes is not None:
            with open(os.path.join(gdir, "config"), "wb") as f:
                f.write(raw_bytes)
        prot, _ = ap_archive._judge_common_dir(gdir)
        return prot

    def test_git_config_protection_rules(self):
        # Unreadable (missing), empty, and non-UTF-8 configs are protected.
        self.assertTrue(self._judge_cfg("missing", None))
        self.assertTrue(self._judge_cfg("empty", b""))
        self.assertTrue(self._judge_cfg("whitespace", b"  \t\n"))
        self.assertTrue(self._judge_cfg("bad-utf8", b'[core]\n\turl = https://x/\xff\xfe\n'))
        # include and includeIf sections are protected.
        self.assertTrue(self._judge_cfg("include", b'[include]\n\tpath = ~/.gitconfig\n'))
        self.assertTrue(self._judge_cfg("includeif", b'[includeIf "gitdir:~/x/"]\n\tpath = ~/.gitconfig\n'))
        # insteadOf key is protected.
        self.assertTrue(self._judge_cfg("insteadof", b'[url "https://example.com/"]\n\tinsteadOf = https://other/\n'))
        # Line containing "url" (any case) with a protected word/repo part across delimiters is protected.
        for i, line in enumerate((
            b'\turl = https://github.com/org/edu-notes.git\n',
            b'\tURL = "git@github.com:org/phone-harness-workspace.git"\n',
            b'\tUrl=/srv/git/acad.git\n',
            b'\turl = https://github.com/org/my-academy-platformer.git\n',
            b'\turl = https://github.com/org/education-x\n',
        )):
            self.assertTrue(self._judge_cfg(f"url-prot-{i}", b"[core]\n" + line), line)
        # Protected name only on another line (e.g. a branch) protects nothing.
        self.assertFalse(self._judge_cfg(
            "branch-only",
            b'[core]\n\tbare = false\n[remote "origin"]\n\turl = https://github.com/org/lifecycle-platform.git\n'
            b'[branch "edu-notes"]\n\tremote = origin\n\tmerge = refs/heads/edu-notes\n',
        ))
        # Non-protected URLs are not protected.
        for i, name in enumerate(("lifecycle-platform", "telephone-y", "academyish", "reeducate", "headphones")):
            self.assertFalse(
                self._judge_cfg(f"url-ok-{i}", f'[remote "origin"]\n\turl = https://github.com/org/{name}.git\n'.encode()),
                name,
            )

    def test_git_worktree_safe_clones_and_linked_worktrees(self):
        import subprocess
        def git(*args):
            subprocess.run(["git", *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)

        def make_repo(name, with_remote=True):
            td = os.path.join(self.tmp, "gws", name)
            repo = os.path.join(td, "repo")
            os.makedirs(repo)
            git("-C", repo, "init", "-q", "-b", "main")
            git("-C", repo, "config", "user.email", "t@example.com")
            git("-C", repo, "config", "user.name", "t")
            self._write(os.path.join(repo, "a.txt"), "hello\n")
            git("-C", repo, "add", "a.txt")
            git("-C", repo, "commit", "-q", "-m", "init")
            if with_remote:
                remote = os.path.join(self.tmp, "gws-remotes", f"{name}.git")
                os.makedirs(remote)
                git("-C", remote, "init", "-q", "--bare")
                git("-C", repo, "remote", "add", "origin", remote)
                git("-C", repo, "push", "-q", "-u", "origin", "main")
            return td, repo

        # Clone with a second unpushed branch -> False.
        td_br, repo_br = make_repo("second-branch")
        git("-C", repo_br, "checkout", "-q", "-b", "extra")
        self._write(os.path.join(repo_br, "b.txt"), "unpushed\n")
        git("-C", repo_br, "add", "b.txt")
        git("-C", repo_br, "commit", "-q", "-m", "extra")
        git("-C", repo_br, "checkout", "-q", "main")
        self.assertFalse(ap_archive.git_worktree_safe(td_br))

        # Clone with a stash -> False.
        td_st, repo_st = make_repo("stash")
        self._write(os.path.join(repo_st, "a.txt"), "changed\n")
        git("-C", repo_st, "stash", "-q")
        self.assertFalse(ap_archive.git_worktree_safe(td_st))

        # Clone without any remote -> False.
        td_norem, _ = make_repo("no-remote", with_remote=False)
        self.assertFalse(ap_archive.git_worktree_safe(td_norem))

        # Clean pushed clone -> True.
        td_ok, _ = make_repo("clean")
        self.assertTrue(ap_archive.git_worktree_safe(td_ok))

        # Linked worktree whose repository has another unpushed branch -> True.
        _, repo_host = make_repo("host-repo")
        git("-C", repo_host, "checkout", "-q", "-b", "other-unpushed")
        self._write(os.path.join(repo_host, "u.txt"), "unpushed\n")
        git("-C", repo_host, "add", "u.txt")
        git("-C", repo_host, "commit", "-q", "-m", "unpushed")
        git("-C", repo_host, "checkout", "-q", "main")
        td_wt = os.path.join(self.tmp, "gws", "linked-wt-td")
        wt_path = os.path.join(td_wt, "wt", "linked")
        os.makedirs(os.path.dirname(wt_path), exist_ok=True)
        git("-C", repo_host, "worktree", "add", "-q", "-b", "wt-br", wt_path, "main")
        git("-C", wt_path, "push", "-q", "-u", "origin", "wt-br")
        self.assertTrue(ap_archive.git_worktree_safe(td_wt))

    def test_rebuildable_outside_git_rejected_ignored_selected(self):
        import subprocess
        # Outside of Git: target with a handwritten file is NOT in the plan.
        p_out = self._write(os.path.join(self.work, "ws-out", "target", "notes.txt"), "handwritten")
        os.utime(p_out, (1000, 1000))
        # Inside Git, ignored by .gitignore: target IS in the plan.
        repo = os.path.join(self.work, "ws-ign", "repo")
        os.makedirs(repo)
        subprocess.run(["git", "-C", repo, "init", "-q", "-b", "main"], check=True, stdout=subprocess.DEVNULL)
        subprocess.run(["git", "-C", repo, "config", "user.email", "t@example.com"], check=True)
        subprocess.run(["git", "-C", repo, "config", "user.name", "t"], check=True)
        self._write(os.path.join(repo, ".gitignore"), "target/\n")
        p_ign = self._write(os.path.join(repo, "target", "out.o"), "build")
        os.utime(p_ign, (1000, 1000))
        with (
            mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}),
            mock.patch.object(ap_archive, "proc_cwds", return_value=set()),
            mock.patch.object(ap_archive, "open_inodes", return_value=set()),
        ):
            selected, _ = ap_archive.select_rebuildable(2_000_000_000_000)
        self.assertEqual([item["dir"] for item in selected], [ap_archive.rel(os.path.join(repo, "target"))])


if __name__ == "__main__":
    unittest.main()
