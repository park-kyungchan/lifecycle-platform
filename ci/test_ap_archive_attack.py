#!/usr/bin/env python3
"""Attack tests for session-record and rule-P protections in scripts/ap-archive.
Each test guards against one distinct break in scripts/ap-archive.
No network, no real roots, scratch dirs only."""
import importlib.machinery
import importlib.util
import json
import os
import subprocess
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

    # 2. TOCTOU: .jsonl replaced with same size/mtime_ns holding protected cwd after session_protected().
    def test_toctou_jsonl_replaced_same_size_mtime_kept(self):
        ap = _load_mod("ap_archive_mod", TOOL)
        ok_cwd = self.neutral_cwd("ok-dir1")
        prot_cwd = self.neutral_cwd("edu-dir")
        self.assertEqual(len(ok_cwd), len(prot_cwd))
        line_ok = json.dumps({"cwd": ok_cwd}) + "\n"
        line_bad = json.dumps({"cwd": prot_cwd}) + "\n"
        self.assertEqual(len(line_ok), len(line_bad))
        j = self.e.make_session("-root-workspace-neutral", "s1", [line_ok.rstrip("\n")])
        st_orig = os.lstat(j)
        rid = self.e.upload_and_verify("session-records")
        swapped = {"done": False}
        orig_open_inodes = ap.open_inodes

        def hook_open_inodes():
            if not swapped["done"]:
                swapped["done"] = True
                tmp_new = j + ".new"
                with open(tmp_new, "w", encoding="utf-8") as f:
                    f.write(line_bad)
                os.utime(tmp_new, ns=(st_orig.st_atime_ns, st_orig.st_mtime_ns))
                os.replace(tmp_new, j)
            return orig_open_inodes()

        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"},
                   "native_key": "w-toctou"}
        with mock.patch.dict(os.environ, self.e.base_env(), clear=True), \
             mock.patch.object(ap, "open_inodes", side_effect=hook_open_inodes), \
             mock.patch.object(ap, "find_word", return_value=(word_id, {
                 "status": "granted", "act_class": "deletion", "target": f"ap-archive:session-records:{rid}",
             }, 55)), \
             mock.patch.object(ap, "ont_read", return_value={"valid": True}), \
             mock.patch.object(ap, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
            ap.do_prune(rid, {"--owner-word": "w-toctou", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertTrue(os.path.exists(j), "deleted session after .jsonl swapped to protected cwd with same size/mtime")

    # 3. Non-JSON constants (NaN, Infinity, -Infinity) accepted by json.loads -> session deleted.
    def test_non_json_constants_kept(self):
        cwd = self.neutral_cwd()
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

    # 8. Trailing space in repo dir name corrupted by `.strip()` on show-toplevel -> rebuildable refused.
    def test_trailing_space_repo_rebuildable_selected(self):
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-space "))
        write_file(os.path.join(repo, ".gitignore"), "target/\n")
        d = os.path.join(repo, "target")
        write_file(os.path.join(d, "a.o"))
        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertEqual(plan.get("dirs"), [d.lstrip("/")], f"trailing-space repo rejected: {plan}")

    # 9. repo_protected does not set LC_ALL=C -> localized "not a git repository" wrongly protects plain dir.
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

    # 10. A prune cut after a nested .jsonl was deleted is finished by the next run;
    #     missing <key>.jsonl keeps remaining files; all-absent session counts already_absent.
    def test_cut_prune_after_nested_jsonl_deleted_finishes(self):
        cwd = self.neutral_cwd()
        j1 = self.e.make_session("-root-workspace-neutral", "s1", [{"cwd": cwd}],
                                 extra_files={"subagents/nested.jsonl": json.dumps({"cwd": cwd}) + "\n",
                                              "subagents/other.txt": "x\n"})
        j2 = self.e.make_session("-root-workspace-neutral", "s2", [{"cwd": cwd}],
                                 extra_files={"subagents/keep.txt": "k\n"})
        j3 = self.e.make_session("-root-workspace-neutral", "s3", [{"cwd": cwd}],
                                 extra_files={"subagents/gone.jsonl": json.dumps({"cwd": cwd}) + "\n"})
        rid = self.e.upload_and_verify("session-records")
        s1_nested = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                 "s1", "subagents", "nested.jsonl")
        s1_other = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                                "s1", "subagents", "other.txt")
        s2_keep = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                               "s2", "subagents", "keep.txt")
        s3_gone = os.path.join(self.e.root_a, "projects", "-root-workspace-neutral",
                               "s3", "subagents", "gone.jsonl")
        os.unlink(s1_nested)
        os.unlink(j2)
        os.unlink(s3_gone)
        os.unlink(j3)
        rc, rec, err = self.e.prune_record(rid)
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(j1))
        self.assertFalse(os.path.exists(s1_other))
        self.assertTrue(os.path.exists(s2_keep))
        self.assertEqual(rec.get("deleted"), 2, rec)
        self.assertEqual(rec.get("already_absent"), 4, rec)
        self.assertEqual(rec.get("kept_protected"), 1, rec)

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


if __name__ == "__main__":
    unittest.main()
