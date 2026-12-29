#!/usr/bin/env python3
"""Attack tests for session-record and rule-P protections in scripts/ap-archive.
Each test guards against one distinct break in scripts/ap-archive.
No network, no real roots, scratch dirs only."""
import errno
import fcntl
import importlib.machinery
import importlib.util
import json
import os
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.dirname(HERE)
TOOL = os.path.join(REPO, "scripts", "ap-archive")


def _load_mod(name, path):
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


keeps = _load_mod("test_ap_archive_keeps", os.path.join(HERE, "test_ap_archive_keeps.py"))
ArchiveEnv = keeps.ArchiveEnv
write_file = keeps.write_file
set_dir_old = keeps.set_dir_old


class AttackTest(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-attack-")
        self.e = ArchiveEnv(self._td.name)

    def tearDown(self):
        self._td.cleanup()

    def neutral_cwd(self, name="neutral-cwd"):
        d = os.path.join(self.e.tmp, name)
        os.makedirs(d, exist_ok=True)
        return d

    # 1. New .jsonl added in session dir between upload and prune is ignored -> session deleted.
    def test_late_subagent_jsonl_in_session_dir_kept(self):
        cwd = self.neutral_cwd()
        prot = os.path.join(self.e.tmp, "edu-late")
        os.makedirs(prot)
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/old.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        write_file(os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                "s1", "subagents", "late.jsonl"),
                   json.dumps({"cwd": prot}) + "\n")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j), "deleted session despite late protected .jsonl on disk")

    # 2. TOCTOU: .jsonl replaced with same size/mtime_ns holding protected cwd at each of the 3 checks in prune_session.
    def _run_toctou_swap(self, swap_at, extra_files=None):
        ap = _load_mod("ap_archive_mod", TOOL)
        ok_cwd = self.neutral_cwd("ok-dir1")
        prot_cwd = self.neutral_cwd("edu-dir")
        self.assertEqual(len(ok_cwd), len(prot_cwd))
        line_ok = json.dumps({"cwd": ok_cwd}) + "\n"
        line_bad = json.dumps({"cwd": prot_cwd}) + "\n"
        self.assertEqual(len(line_ok), len(line_bad))
        j = self.e.make_session("-root-workspace-neutral", "s1", [line_ok.rstrip("\n")], extra_files=extra_files)
        st_orig = os.lstat(j)
        rid = self.e.upload_and_verify("session-records")
        counts = {"open": 0, "stamps": 0, "loop_stamps": 0, "unlinks": 0}
        orig_open_inodes = ap.open_inodes
        orig_stamps_ok = ap._jsonl_stamps_ok
        orig_probe = ap.probe

        def do_swap():
            tmp_new = j + ".new"
            with open(tmp_new, "w", encoding="utf-8") as f:
                f.write(line_bad)
            os.utime(tmp_new, ns=(st_orig.st_atime_ns, st_orig.st_mtime_ns))
            os.replace(tmp_new, j)

        def hook_open_inodes():
            counts["open"] += 1
            if swap_at == counts["open"]:
                do_swap()
            return orig_open_inodes()

        def hook_stamps_ok(*args, **kwargs):
            counts["stamps"] += 1
            if len(args) >= 2 or "skip" in kwargs:
                counts["loop_stamps"] += 1
            return orig_stamps_ok(*args, **kwargs)

        def hook_probe(row, held, delete=False):
            res = orig_probe(row, held, delete=delete)
            if delete and res == "deleted":
                counts["unlinks"] += 1
                if swap_at == "after_first_unlink" and counts["unlinks"] == 1:
                    do_swap()
            return res

        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": "w-toctou"}
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "open_inodes", side_effect=hook_open_inodes), \
             mock.patch.object(ap, "_jsonl_stamps_ok", side_effect=hook_stamps_ok), \
             mock.patch.object(ap, "probe", side_effect=hook_probe), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}), \
             mock.patch.object(ap, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
            rec = ap.do_prune(rid, {"--owner-word": "w-toctou", "--client": "c", "--agent": "a", "--session": "s"})
        return j, rec, counts

    def test_toctou_jsonl_replaced_at_first_open_inodes_kept(self):
        j, rec, counts = self._run_toctou_swap(swap_at=1)
        self.assertTrue(os.path.exists(j), "deleted session after .jsonl swapped before check 1")
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("kept_protected"), 1, rec)
        self.assertEqual(counts["open"], 1, f"check 1 did not stop before 2nd open_inodes(): {counts}")

    def test_toctou_jsonl_replaced_at_second_open_inodes_kept(self):
        j, rec, counts = self._run_toctou_swap(swap_at=2)
        self.assertTrue(os.path.exists(j), "deleted session after .jsonl swapped before check 2")
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("kept_protected"), 1, rec)
        self.assertEqual(counts["loop_stamps"], 0, f"check 2 did not stop before delete loop check 3: {counts}")

    def test_toctou_jsonl_replaced_after_first_unlink_kept(self):
        j, rec, counts = self._run_toctou_swap(swap_at="after_first_unlink", extra_files={"a.txt": "x\n"})
        a = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1", "a.txt")
        self.assertFalse(os.path.exists(a), rec)
        self.assertTrue(os.path.exists(j), "deleted swapped .jsonl after first unlink (check 3 missed)")
        self.assertEqual(rec.get("deleted"), 1, rec)
        self.assertEqual(rec.get("kept_protected"), 1, rec)
        self.assertEqual(counts["unlinks"], 1, counts)

    def test_late_nested_jsonl_before_first_unlink_kept(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        cwd = self.neutral_cwd()
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/old.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        late = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                            "s1", "subagents", "late.jsonl")
        old_txt = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                               "s1", "subagents", "old.txt")
        calls = {"open": 0}
        orig_open_inodes = ap.open_inodes

        def hook_open_inodes():
            calls["open"] += 1
            if calls["open"] == 2:
                write_file(late, json.dumps({"cwd": cwd}) + "\n")
            return orig_open_inodes()

        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": "w-late"}
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "open_inodes", side_effect=hook_open_inodes), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}), \
             mock.patch.object(ap, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
            rec = ap.do_prune(rid, {"--owner-word": "w-late", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(calls["open"], 2, calls)
        self.assertTrue(os.path.exists(j), rec)
        self.assertTrue(os.path.exists(old_txt), rec)
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)

    # 3. Non-JSON constants (NaN, Infinity, -Infinity) accepted by json.loads -> session deleted.
    def test_non_json_constants_kept(self):
        for tok in ("NaN", "Infinity", "-Infinity"):
            with self.subTest(token=tok):
                td = tempfile.TemporaryDirectory(prefix="ap-attack-nan-")
                try:
                    e = ArchiveEnv(td.name)
                    c = os.path.join(td.name, "plain")
                    os.makedirs(c)
                    j = e.make_session("-root-workspace-neutral", "s1", [f'{{"cwd":{json.dumps(c)},"x":{tok}}}'])
                    rid = e.upload_and_verify("session-records")
                    rc, _, err = e.prune_record(rid)
                    self.assertEqual(rc, 0, err)
                    self.assertTrue(os.path.exists(j), f"deleted session containing non-JSON {tok}")
                finally:
                    td.cleanup()

    # 4. UTF-8 BOM at start of JSON line accepted by json.loads(bytes) -> session deleted.
    def test_utf8_bom_line_kept(self):
        cwd = self.neutral_cwd()
        pdir = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral")
        os.makedirs(pdir, exist_ok=True)
        j = os.path.join(pdir, "s1.jsonl")
        with open(j, "wb") as f:
            f.write(b"\xef\xbb\xbf" + (json.dumps({"cwd": cwd}) + "\n").encode("utf-8"))
        os.utime(j, (keeps.OLD_TS, keeps.OLD_TS))
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j), "deleted session with UTF-8 BOM non-JSON line")

    # 5. Normal linked worktree (no extensions.worktreeConfig) fails `git config --worktree` -> kept_protected.
    def test_default_linked_worktree_not_protected(self):
        main = self.e.init_repo(os.path.join(self.e.tmp, "neutral-main"))
        wt = os.path.join(self.e.tmp, "neutral-wt")
        self.e.git(["worktree", "add", "-b", "br", wt], cwd=main)
        j_main = self.e.make_session("-root-workspace-neutral", "sm", [{"cwd": main}])
        j_wt = self.e.make_session("-root-workspace-neutral", "sw", [{"cwd": wt}])
        rid = self.e.upload_and_verify("session-records")
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j_main), f"main repo with linked wt wrongly kept: {rec}")
        self.assertFalse(os.path.exists(j_wt), f"clean default linked wt wrongly kept: {rec}")

    # 6. Deeply nested JSON object raises RecursionError -> whole prune crashes instead of keeping only that session.
    def test_deep_nested_json_object_kept_and_neighbor_deleted(self):
        cwd = self.neutral_cwd()
        # Deeper than the limit of every Python that runs this: the limit of the C scanner differs between versions.
        deep = ('{"a":' * 500000) + f'{{"cwd":{json.dumps(cwd)}}}' + ('}' * 500000)
        j_bad = self.e.make_session("-root-workspace-neutral", "s-deep", [deep])
        j_ok = self.e.make_session("-root-workspace-neutral", "s-ok", [{"cwd": cwd}])
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, f"prune crashed rc={rc} err={err}")
        self.assertTrue(os.path.exists(j_bad))
        self.assertFalse(os.path.exists(j_ok))

    # 7. Lone UTF-16 surrogate in cwd raises UnicodeEncodeError -> whole prune crashes.
    def test_lone_surrogate_cwd_kept_and_neighbor_deleted(self):
        cwd = self.neutral_cwd()
        j_bad = self.e.make_session("-root-workspace-neutral", "s-sur",
                                    [f'{{"cwd":{json.dumps(cwd)[:-1]}/\\ud800"}}'])
        j_ok = self.e.make_session("-root-workspace-neutral", "s-ok", [{"cwd": cwd}])
        rid = self.e.upload_and_verify("session-records")
        rc, _, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, f"prune crashed rc={rc} err={err}")
        self.assertTrue(os.path.exists(j_bad))
        self.assertFalse(os.path.exists(j_ok))

    # 8. repo_protected does not set LC_ALL=C -> localized "not a git repository" wrongly protects plain dir.
    def test_localized_git_non_repo_not_protected(self):
        plain = self.neutral_cwd()
        real_git = keeps.shutil.which("git")
        wrap = os.path.join(self.e.bin, "git")
        write_file(wrap, (
            "#!/usr/bin/env bash\n"
            'if [ "${LC_ALL:-}" = "fr_FR.UTF-8" ] || [ "${LANG:-}" = "fr_FR.UTF-8" ]; then\n'
            '  for arg in "$@"; do\n'
            '    if [ "$arg" = "rev-parse" ]; then\n'
            '      echo "fatal: ni ceci ni aucun de ses repertoires parents n\'est un depot git" >&2\n'
            "      exit 128\n"
            "    fi\n"
            "  done\n"
            "fi\n"
            f'exec "{real_git}" "$@"\n'
        ), mode=0o755)
        os.chmod(wrap, 0o755)
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": plain}])
        rid = self.e.upload_and_verify("session-records")
        rc, rec, err = self.e.prune_record(rid, extra_env={"LC_ALL": "fr_FR.UTF-8", "LANG": "fr_FR.UTF-8"})
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j), f"plain dir wrongly kept under non-English locale: {rec}")

    # 10. A prune cut after the first unlink records <state>/<id>.started.jsonl (0600) and is finished by the next run;
    #     closing removes the marker file; absent nested .jsonl without the marker keeps the session; renamed to .bak keeps.
    def test_cut_prune_after_first_unlink_finishes_and_cleans_marker(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        cwd = self.neutral_cwd()
        j1 = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                 extra_files={"subagents/nested.jsonl": json.dumps({"cwd": cwd}) + "\n",
                                              "subagents/other.txt": "x\n"})
        j2 = self.e.make_session("-root-workspace-neutral", "s2", [{"cwd": cwd}],
                                 extra_files={"subagents/nested.jsonl": json.dumps({"cwd": cwd}) + "\n",
                                              "subagents/keep.txt": "k\n"})
        j3 = self.e.make_session("-root-workspace-neutral", "s3", [{"cwd": cwd}],
                                 extra_files={"subagents/gone.jsonl": json.dumps({"cwd": cwd}) + "\n"})
        rid = self.e.upload_and_verify("session-records")
        s1_nested = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                 "s1", "subagents", "nested.jsonl")
        s1_other = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                "s1", "subagents", "other.txt")
        s2_nested = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                 "s2", "subagents", "nested.jsonl")
        s2_keep = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                               "s2", "subagents", "keep.txt")
        s3_gone = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                               "s3", "subagents", "gone.jsonl")
        os.unlink(s2_nested)
        os.unlink(s3_gone)
        os.unlink(j3)

        # Cut run 1 immediately after the first unlink of s1 (subagents/nested.jsonl).
        orig_probe = ap.probe
        marker = os.path.join(self.e.state, f"{rid}.started.jsonl")

        class CutRun(BaseException):
            pass

        def cut_after_first(row, held, delete=False):
            res = orig_probe(row, held, delete=delete)
            if delete and res == "deleted":
                raise CutRun()
            return res

        wkey = f"w-{rid[-12:]}"
        self.e.add_word(wkey, f"ap-archive:session-records:{rid}")
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": wkey}
        states = []
        orig_state = ap.State

        def make_state():
            st = orig_state()
            states.append(st)
            return st

        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "State", side_effect=make_state), \
             mock.patch.object(ap, "probe", side_effect=cut_after_first), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}):
            try:
                with self.assertRaises(CutRun):
                    ap.do_prune(rid, {"--owner-word": wkey, "--client": "cli", "--agent": "ag", "--session": "s1"})
            finally:
                for st in states:
                    st.unlock()

        self.assertFalse(os.path.exists(s1_nested))
        self.assertTrue(os.path.exists(s1_other))
        self.assertTrue(os.path.exists(j1))
        self.assertTrue(os.path.isfile(marker))
        self.assertEqual(os.lstat(marker).st_mode & 0o777, 0o600)

        # Next run sees s1 in started.jsonl, finishes s1, keeps s2, counts s3 already_absent, and removes marker.
        rc, rec, err = self.e.run("prune", rid, "--owner-word", wkey, "--client", "cli", "--agent", "ag", "--session", "s1")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j1))
        self.assertFalse(os.path.exists(s1_other))
        self.assertTrue(os.path.exists(j2))
        self.assertTrue(os.path.exists(s2_keep))
        self.assertFalse(os.path.exists(marker))
        self.assertEqual(rec.get("deleted"), 2, rec)
        self.assertEqual(rec.get("already_absent"), 4, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)

    def test_started_marker_broken_tail_line_does_not_swallow_next_key(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        cwd = self.neutral_cwd()
        j1 = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                 extra_files={"subagents/nested.jsonl": json.dumps({"cwd": cwd}) + "\n",
                                              "subagents/other.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        s1_nested = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                 "s1", "subagents", "nested.jsonl")
        s1_other = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                "s1", "subagents", "other.txt")
        marker = os.path.join(self.e.state, f"{rid}.started.jsonl")
        write_file(marker, '"half-written', mode=0o600)
        orig_probe = ap.probe

        class CutRun(BaseException):
            pass

        def cut_after_first(row, held, delete=False):
            res = orig_probe(row, held, delete=delete)
            if delete and res == "deleted":
                raise CutRun()
            return res

        wkey = f"w-{rid[-12:]}"
        self.e.add_word(wkey, f"ap-archive:session-records:{rid}")
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": wkey}
        states = []
        orig_state = ap.State

        def make_state():
            st = orig_state()
            states.append(st)
            return st

        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "State", side_effect=make_state), \
             mock.patch.object(ap, "probe", side_effect=cut_after_first), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}):
            try:
                with self.assertRaises(CutRun):
                    ap.do_prune(rid, {"--owner-word": wkey, "--client": "cli", "--agent": "ag", "--session": "s1"})
            finally:
                for st in states:
                    st.unlock()

        self.assertFalse(os.path.exists(s1_nested))
        self.assertTrue(os.path.exists(s1_other))
        self.assertTrue(os.path.exists(j1))
        rc, rec, err = self.e.run("prune", rid, "--owner-word", wkey, "--client", "cli", "--agent", "ag", "--session", "s1")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j1))
        self.assertFalse(os.path.exists(s1_other))
        self.assertFalse(os.path.exists(marker))
        self.assertEqual(rec.get("deleted"), 2, rec)
        self.assertEqual(rec.get("already_absent"), 1, rec)
        self.assertEqual(rec.get("kept_protected"), 0, rec)

    def test_nested_jsonl_removed_before_prune_kept(self):
        cwd = self.neutral_cwd()
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/nested.jsonl": json.dumps({"cwd": cwd}) + "\n",
                                             "subagents/other.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        pdir = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1", "subagents")
        os.unlink(os.path.join(pdir, "nested.jsonl"))
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j))
        self.assertTrue(os.path.exists(os.path.join(pdir, "other.txt")))
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("already_absent"), 1, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)

    def test_nested_jsonl_renamed_to_bak_before_prune_kept(self):
        cwd = self.neutral_cwd()
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/nested.jsonl": json.dumps({"cwd": cwd}) + "\n",
                                             "subagents/other.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        pdir = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1", "subagents")
        os.rename(os.path.join(pdir, "nested.jsonl"), os.path.join(pdir, "nested.jsonl.bak"))
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j))
        self.assertTrue(os.path.exists(os.path.join(pdir, "other.txt")))
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("already_absent"), 1, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)

    def test_inplace_append_to_judged_unmanifested_jsonl_kept(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        cwd = self.neutral_cwd()
        prot = os.path.join(self.e.tmp, "edu-late")
        os.makedirs(prot)
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/old.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        extra = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                             "s1", "subagents", "extra.jsonl")
        write_file(extra, json.dumps({"cwd": cwd}) + "\n")
        ino_before = os.lstat(extra).st_ino
        calls = {"open": 0}
        orig_open_inodes = ap.open_inodes

        def hook_open_inodes():
            calls["open"] += 1
            if calls["open"] == 2:
                with open(extra, "ab") as f:
                    f.write((json.dumps({"cwd": prot}) + "\n").encode("utf-8"))
            return orig_open_inodes()

        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": "w-append"}
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "open_inodes", side_effect=hook_open_inodes), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}), \
             mock.patch.object(ap, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
            rec = ap.do_prune(rid, {"--owner-word": "w-append", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(os.lstat(extra).st_ino, ino_before)
        self.assertTrue(os.path.exists(j), rec)
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)

    def test_append_during_repo_walk_keeps_session_and_rolls_back_mark(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        cwd = self.neutral_cwd()
        prot = os.path.join(self.e.tmp, "edu-walk-late")
        os.makedirs(prot)
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/old.txt": "x\n"})
        old_txt = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                               "s1", "subagents", "old.txt")
        rid = self.e.upload_and_verify("session-records")
        calls = {"walk": 0}
        orig_walk = ap._dir_has_repo_if_present

        def hook_walk(abs_dir):
            calls["walk"] += 1
            if calls["walk"] == 2:
                with open(j, "ab") as f:
                    f.write((json.dumps({"cwd": prot}) + "\n").encode("utf-8"))
            return orig_walk(abs_dir)

        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": "w-walk"}
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "_dir_has_repo_if_present", side_effect=hook_walk), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}), \
             mock.patch.object(ap, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
            rec = ap.do_prune(rid, {"--owner-word": "w-walk", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(calls["walk"], 2, calls)
        self.assertTrue(os.path.exists(j), rec)
        self.assertTrue(os.path.exists(old_txt), rec)
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True):
            self.assertEqual(ap.State().read_started(rid), set())

    def test_append_started_truncates_on_oserror(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True):
            st = ap.State()
            rid = "r-trunc"
            st.append_started(rid, "session-one")
            before = os.path.getsize(st.started_path(rid))
            with open(st.started_path(rid), "rb") as f:
                content_before = f.read()
            orig_write = ap.os.write
            writes = {"n": 0}

            def fail_write(fd, buf):
                writes["n"] += 1
                orig_write(fd, bytes(buf)[:3])
                raise OSError(28, "No space left on device")

            with mock.patch.object(ap.os, "write", side_effect=fail_write):
                with self.assertRaises(OSError):
                    st.append_started(rid, "session-two")
            self.assertEqual(writes["n"], 1)
            self.assertEqual(os.path.getsize(st.started_path(rid)), before)
            with open(st.started_path(rid), "rb") as f:
                self.assertEqual(f.read(), content_before)
            self.assertEqual(st.read_started(rid), {"session-one"})

    def test_unwritable_started_marker_refuses_or_fails_keeping_restorable(self):
        cwd = self.neutral_cwd()
        j = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                extra_files={"subagents/other.txt": "x\n"})
        rid = self.e.upload_and_verify("session-records")
        target = os.path.join(self.e.tmp, "real-marker")
        write_file(target, "")
        os.symlink(target, os.path.join(self.e.state, f"{rid}.started.jsonl"))
        rc, out, err = self.e.prune_record(rid)
        self.assertEqual(rc, 2, (out, err))
        self.assertEqual(err, '{"error":{"code":"state_write_failed"}}')
        self.assertEqual(out, "")
        self.assertTrue(os.path.exists(j))
        self.assertTrue(os.path.exists(os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                                    "s1", "subagents", "other.txt")))
        with open(os.path.join(self.e.state, "log.jsonl"), encoding="utf-8") as f:
            last = json.loads(f.read().strip().splitlines()[-1])
        self.assertEqual(last["state"], "restorable")
        with open(self.e.words_path, encoding="utf-8") as f:
            words = json.load(f)
        self.assertEqual(words[-1]["status"], "granted")

        # When something was already deleted in an earlier session, exit 3 with record kept restorable.
        ap = _load_mod("ap_archive_mod", TOOL)
        td2 = tempfile.TemporaryDirectory(prefix="ap-attack-mk-")
        try:
            e2 = ArchiveEnv(td2.name)
            cwd2 = os.path.join(td2.name, "neutral-cwd")
            os.makedirs(cwd2, exist_ok=True)
            j1 = e2.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd2}])
            j2 = e2.make_session("-root-workspace-neutral", "s2", [{"cwd": cwd2}])
            rid2 = e2.upload_and_verify("session-records")
            wkey2 = f"w-{rid2[-12:]}"
            e2.add_word(wkey2, f"ap-archive:session-records:{rid2}")
            orig_append = ap.State.append_started
            calls = {"n": 0}

            def fail_second(self_state, r, k):
                calls["n"] += 1
                if calls["n"] == 2:
                    raise OSError(13, "Permission denied")
                return orig_append(self_state, r, k)

            with mock.patch.dict(os.environ, e2.base_env(), clear=True), \
                 mock.patch.object(ap.State, "append_started", fail_second):
                with self.assertRaises(ap.Stop) as ctx:
                    ap.do_prune(rid2, {"--owner-word": wkey2, "--client": "cli", "--agent": "ag", "--session": "s1"})
            self.assertEqual(ctx.exception.exit_code, 3)
            self.assertEqual(ctx.exception.code, "state_write_failed")
            self.assertEqual(ctx.exception.line.get("state"), "restorable")
            self.assertFalse(os.path.exists(j1))
            self.assertTrue(os.path.exists(j2))
            with open(os.path.join(e2.state, "log.jsonl"), encoding="utf-8") as f:
                last2 = json.loads(f.read().strip().splitlines()[-1])
            self.assertEqual(last2["state"], "restorable")
            with open(e2.words_path, encoding="utf-8") as f:
                words2 = json.load(f)
            self.assertEqual(words2[-1]["status"], "granted")
        finally:
            td2.cleanup()

        # When a first session was wholly absent and its empty directories were removed,
        # failing to write the second session's mark exits 3 with record kept restorable.
        td3 = tempfile.TemporaryDirectory(prefix="ap-attack-rmdir-")
        try:
            e3 = ArchiveEnv(td3.name)
            cwd3 = os.path.join(td3.name, "neutral-cwd")
            os.makedirs(cwd3, exist_ok=True)
            j1 = e3.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd3}],
                                 extra_files={"subagents/x.txt": "x\n"})
            j2 = e3.make_session("-root-workspace-neutral", "s2", [{"cwd": cwd3}])
            rid3 = e3.upload_and_verify("session-records")
            s1_dir = os.path.join(e3.root_a, "projects", "-root-workspace-neutral", "s1")
            os.unlink(j1)
            os.unlink(os.path.join(s1_dir, "subagents", "x.txt"))
            wkey3 = f"w-{rid3[-12:]}"
            e3.add_word(wkey3, f"ap-archive:session-records:{rid3}")

            with mock.patch.dict(os.environ, e3.base_env(), clear=True), \
                 mock.patch.object(ap.State, "append_started", side_effect=OSError(13, "Permission denied")):
                with self.assertRaises(ap.Stop) as ctx:
                    ap.do_prune(rid3, {"--owner-word": wkey3, "--client": "cli", "--agent": "ag", "--session": "s1"})
            self.assertEqual(ctx.exception.exit_code, 3)
            self.assertEqual(ctx.exception.code, "state_write_failed")
            self.assertEqual(ctx.exception.line.get("state"), "restorable")
            self.assertFalse(os.path.exists(s1_dir))
            self.assertTrue(os.path.exists(j2))
            with open(os.path.join(e3.state, "log.jsonl"), encoding="utf-8") as f:
                last3 = json.loads(f.read().strip().splitlines()[-1])
            self.assertEqual(last3["state"], "restorable")
            with open(e3.words_path, encoding="utf-8") as f:
                words3 = json.load(f)
            self.assertEqual(words3[-1]["status"], "granted")
        finally:
            td3.cleanup()

    # 11. repo_protected judges only location-bearing config entries (remote/submodule URLs, insteadof/pushinsteadof
    #     with base, core.worktree, include/includeif paths), not branch or remote names.
    def test_repo_protected_branch_name_vs_locations(self):
        r_branch = self.e.init_repo(os.path.join(self.e.tmp, "neutral-br"))
        self.e.git(["remote", "add", "origin", "https://example.com/clean.git"], cwd=r_branch)
        self.e.git(["checkout", "-b", "gang-a/academy-database"], cwd=r_branch)
        self.e.git(["config", "branch.gang-a/academy-database.remote", "origin"], cwd=r_branch)
        self.e.git(["config", "branch.gang-a/academy-database.merge", "refs/heads/gang-a/academy-database"], cwd=r_branch)

        r_remote = self.e.init_repo(os.path.join(self.e.tmp, "neutral-rem"))
        self.e.git(["remote", "add", "origin", "https://example.com/academy-repo.git"], cwd=r_remote)

        r_instead = self.e.init_repo(os.path.join(self.e.tmp, "neutral-inst"))
        self.e.git(["config", "url.https://example.com/phone/.insteadOf", "short:"], cwd=r_instead)

        r_push_instead = self.e.init_repo(os.path.join(self.e.tmp, "neutral-pinst"))
        self.e.git(["config", "url.https://example.com/clean/.pushInsteadOf", "edu:"], cwd=r_push_instead)

        j_br = self.e.make_session("-root-workspace-neutral", "s-br", [{"cwd": r_branch}])
        j_rem = self.e.make_session("-root-workspace-neutral", "s-rem", [{"cwd": r_remote}])
        j_inst = self.e.make_session("-root-workspace-neutral", "s-inst", [{"cwd": r_instead}])
        j_pinst = self.e.make_session("-root-workspace-neutral", "s-pinst", [{"cwd": r_push_instead}])
        rid = self.e.upload_and_verify("session-records")
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j_br), f"branch name wrongly protected neutral repo: {rec}")
        self.assertTrue(os.path.exists(j_rem), f"remote url failed to protect repo: {rec}")
        self.assertTrue(os.path.exists(j_inst), f"insteadOf base failed to protect repo: {rec}")
        self.assertTrue(os.path.exists(j_pinst), f"pushInsteadOf value failed to protect repo: {rec}")

    # 12. All-absent session removes emptied dirs while leaving any dir holding an entry (R26).
    def test_all_absent_session_removes_only_empty_dirs(self):
        cwd = self.neutral_cwd()
        j1 = self.e.make_session("-root-workspace-neutral", "s-empty", [{"cwd": cwd}],
                                 extra_files={"subagents/gone.txt": "x\n"})
        j2 = self.e.make_session("-root-workspace-neutral", "s-nonempty", [{"cwd": cwd}],
                                 extra_files={"empty/gone.txt": "x\n", "keepdir/gone.txt": "y\n"})
        rid = self.e.upload_and_verify("session-records")
        pdir = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral")
        os.unlink(j1)
        os.unlink(os.path.join(pdir, "s-empty", "subagents", "gone.txt"))
        os.unlink(j2)
        os.unlink(os.path.join(pdir, "s-nonempty", "empty", "gone.txt"))
        os.unlink(os.path.join(pdir, "s-nonempty", "keepdir", "gone.txt"))
        extra = write_file(os.path.join(pdir, "s-nonempty", "keepdir", "extra.txt"), "keep\n")

        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(os.path.join(pdir, "s-empty")))
        self.assertFalse(os.path.exists(os.path.join(pdir, "s-nonempty", "empty")))
        self.assertTrue(os.path.exists(os.path.join(pdir, "s-nonempty", "keepdir")))
        self.assertTrue(os.path.exists(extra))
        self.assertEqual(rec.get("already_absent"), 5, rec)
        self.assertEqual(rec.get("deleted"), 0, rec)

    # 13. extensions.worktreeConfig=true in repo config is not hidden by an included false.
    def test_included_worktree_config_false_cannot_hide_protected_worktree(self):
        repo = self.e.init_repo(os.path.join(self.e.tmp, "neutral-wtinc"))
        inc = write_file(os.path.join(self.e.tmp, "neutral-disable.cfg"),
                         "[extensions]\n\tworktreeConfig = false\n")
        self.e.git(["config", "extensions.worktreeConfig", "true"], cwd=repo)
        self.e.git(["config", "include.path", inc], cwd=repo)
        write_file(os.path.join(repo, ".git", "config.worktree"),
                   '[remote "origin"]\n\turl = https://example.com/edu-hidden.git\n')
        j = self.e.make_session("-root-workspace-neutral", "s-wtinc", [{"cwd": repo}])
        rid = self.e.upload_and_verify("session-records")
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(j), f"included worktreeConfig=false hid config.worktree: {rec}")

    # 14. Rule P table: each location-bearing config key protects when holding a word and does not when neutral.
    def test_repo_protected_config_table(self):
        inc_bad = write_file(os.path.join(self.e.tmp, "acad-inc.cfg"), "")
        inc_ok = write_file(os.path.join(self.e.tmp, "plain-inc.cfg"), "")
        incif_bad = write_file(os.path.join(self.e.tmp, "academy-if.cfg"), "")
        incif_ok = write_file(os.path.join(self.e.tmp, "plain-if.cfg"), "")
        wt_bad = os.path.join(self.e.tmp, "education-wt")
        wt_ok = os.path.join(self.e.tmp, "plain-wt")
        os.makedirs(wt_bad, exist_ok=True)
        os.makedirs(wt_ok, exist_ok=True)

        cases = [
            ("pushurl", "remote.origin.pushurl", "https://example.com/edu-push.git",
             "https://example.com/plain-push.git"),
            ("suburl", "submodule.sub.url", "https://example.com/phone-sub.git",
             "https://example.com/plain-sub.git"),
            ("incif", "includeif.gitdir:foo/.path", incif_bad, incif_ok),
            ("inc", "include.path", inc_bad, inc_ok),
            ("worktree", "core.worktree", wt_bad, wt_ok),
        ]
        sessions = []
        for tag, key, bad_val, ok_val in cases:
            for side, val, expect_kept in (("bad", bad_val, True), ("ok", ok_val, False)):
                repo = self.e.init_repo(os.path.join(self.e.tmp, f"p-{tag}-{side}"))
                self.e.git(["config", key, val], cwd=repo)
                j = self.e.make_session("-root-workspace-neutral", f"s-{tag}-{side}", [{"cwd": repo}])
                sessions.append((tag, key, side, expect_kept, j))

        rid = self.e.upload_and_verify("session-records")
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        for tag, key, side, expect_kept, j in sessions:
            with self.subTest(key=key, side=side):
                self.assertEqual(os.path.exists(j), expect_kept,
                                 f"{key} ({side}) expected kept={expect_kept}: {rec}")

    # spec: specs/ap/archive.md#R60
    def test_cut_prune_held_at_next_run_deletes_nothing_more(self):
        cwd = self.neutral_cwd()
        nested = json.dumps({"cwd": cwd}) + "\n"
        j = self.e.make_session(
            "-root-workspace-neutral", "s1", [{"cwd": cwd}],
            extra_files={"subagents/a.jsonl": nested, "subagents/b.txt": "keep\n"},
        )
        sdir = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1")
        a_jsonl = os.path.join(sdir, "subagents", "a.jsonl")
        b_txt = os.path.join(sdir, "subagents", "b.txt")
        rid = self.e.upload_and_verify("session-records")
        # Simulate a cut prune: one nested .jsonl already unlinked and session key in <id>.started.jsonl.
        os.unlink(a_jsonl)
        started = os.path.join(self.e.state, f"{rid}.started.jsonl")
        write_file(started, json.dumps(sdir.lstrip("/")) + "\n", mode=0o600)
        # Hold the session's cwd before the next prune run.
        hp = os.path.join(self.e.state, "held-paths.json")
        write_file(hp, json.dumps({"schema_version": 1, "held": [cwd]}) + "\n", mode=0o600)
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertEqual(rec["deleted"], 0, rec)
        self.assertEqual(rec["already_absent"], 1, rec)
        self.assertEqual(rec["kept_with_session"], 2, rec)
        self.assertEqual(rec["kept_held"], 2, rec)
        self.assertTrue(os.path.exists(j), "deleted session .jsonl despite held-paths.json")
        self.assertTrue(os.path.exists(b_txt), "deleted remaining session file despite held-paths.json")

    def _run_prune(self, ap, rid, *extra):
        wid = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "w-lease"}
        states, orig_cls = [], ap.State
        try:
            with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
                 mock.patch.object(ap, "State", side_effect=lambda: (s := orig_cls(), states.append(s), s)[0]), \
                 mock.patch.object(ap, "find_word", return_value=(wid, {"status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}"}, 55)), \
                 mock.patch.object(ap, "ont_read", return_value={"valid": True}), \
                 mock.patch.object(ap, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
                for c in extra: c.__enter__()
                try: return ap.do_prune(rid, {"--owner-word": "w-lease", "--client": "c", "--agent": "a", "--session": "s"})
                finally:
                    for c in reversed(extra): c.__exit__(None, None, None)
        finally:
            for s in states: s.unlock()

    def test_prune_session_lease_blocks_late_open_and_error_and_bounds_scans(self):
        ap, cwd = _load_mod("ap_archive_mod", TOOL), self.neutral_cwd()
        self.e.make_session("-root-workspace-neutral", "s2", [{"cwd": cwd}], extra_files={f"f{i:03d}.txt": "x\n" for i in range(299)})
        rid, scans, orig_open = self.e.upload_and_verify("session-records"), [0], ap.open_inodes
        rec = self._run_prune(ap, rid, mock.patch.object(ap, "open_inodes", side_effect=lambda: (scans.__setitem__(0, scans[0] + 1) or orig_open())))
        self.assertEqual((rec["deleted"], scans[0]), (300, 3), rec)
        for mode in ("reader", "mmap", "error"):
            with self.subTest(mode=mode):
                self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}], extra_files={"a.txt": "aaaa\n", "b.txt": "bbbb\n"})
                rid, bpath = self.e.upload_and_verify("session-records"), os.path.join(self.e.root_a, "projects", "-root-workspace-neutral", "s1", "b.txt")
                holder, unlinks, orig_probe, orig_fcntl = [], [0], ap.probe, fcntl.fcntl
                def spy_probe(row, held, delete=False):
                    res = orig_probe(row, held, delete=delete)
                    if delete and res == "deleted":
                        unlinks[0] += 1
                        if mode != "error" and unlinks[0] == 1:
                            p = subprocess.Popen([sys.executable, "-c", "import mmap,os,sys; fd=os.open(sys.argv[1],os.O_RDONLY); " + ("m=mmap.mmap(fd,0,access=mmap.ACCESS_READ); os.close(fd); " if mode == "mmap" else "") + "print('r',flush=True); sys.stdin.readline()", bpath], stdin=subprocess.PIPE, stdout=subprocess.PIPE, text=True)
                            assert p.stdout.readline().strip() == "r"; holder.append(p)
                    return res
                def spy_fcntl(fd, cmd, arg=0):
                    if mode == "error" and cmd == fcntl.F_SETLEASE: raise OSError(errno.EOPNOTSUPP, "no lease")
                    return orig_fcntl(fd, cmd, arg)
                try: rec = self._run_prune(ap, rid, mock.patch.object(ap, "probe", side_effect=spy_probe), mock.patch.object(ap.fcntl, "fcntl", side_effect=spy_fcntl))
                finally:
                    for p in holder: p.stdin.close(); p.stdout.close(); p.wait(timeout=5)
                self.assertTrue(os.path.exists(bpath), rec)
                self.assertEqual((rec["deleted"], rec["kept_open"], rec["kept_with_session"]), (0, 1, 2) if mode == "error" else (1, 1, 1), rec)


if __name__ == "__main__":
    unittest.main()
