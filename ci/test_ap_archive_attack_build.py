#!/usr/bin/env python3
"""Attack tests for the task-dir and rebuildable keep rules of scripts/ap-archive.
Each test asserts the required behavior and guards against one distinct break in scripts/ap-archive."""
import importlib.machinery
import importlib.util
import os
import tempfile
import unittest

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
_keeps_path = os.path.join(REPO, "ci", "test_ap_archive_keeps.py")
_loader = importlib.machinery.SourceFileLoader("ap_archive_keeps", _keeps_path)
_spec = importlib.util.spec_from_loader(_loader.name, _loader)
keeps = importlib.util.module_from_spec(_spec)
_loader.exec_module(keeps)


class AttackBase(unittest.TestCase):
    def setUp(self):
        self._td = tempfile.TemporaryDirectory(prefix="ap-attack-")
        self.e = keeps.ArchiveEnv(self._td.name)

    def tearDown(self):
        self._td.cleanup()


class TestRebuildableAndTaskDirAttacks(AttackBase):
    def test_core_worktree_cannot_shadow_protected_repo(self):
        """A protected repo whose core.worktree points to a clean enclosing repo must not lose sub/target."""
        edu_repo = self.e.init_repo(os.path.join(self.e.tmp, "edu-main"))
        outer = self.e.init_repo(os.path.join(self.e.work, "ws-cw", "outer"))
        keeps.write_file(os.path.join(outer, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=outer)
        self.e.git(["commit", "-m", "ignore"], cwd=outer)

        sub = os.path.join(outer, "sub")
        target = os.path.join(sub, "target")
        secret = keeps.write_file(os.path.join(target, "tracked.o"), "edu data\n")
        self.e.git(["config", "core.worktree", outer], cwd=edu_repo)
        keeps.write_file(os.path.join(sub, ".git"), f"gitdir: {os.path.join(edu_repo, '.git')}\n")
        keeps.set_dir_old(outer)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(target.lstrip("/"), plan.get("dirs", []), "plan-rebuildable selected protected core.worktree target")
        rid = self.e.write_planned_rebuildable([target])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(secret), f"deleted {secret} belonging to protected repo via core.worktree shadowing")

    def test_negated_gitignore_file_is_not_deleted(self):
        """With target/* and !target/keep.txt, target/keep.txt is un-ignored and must not be deleted."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-neg"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/*\n!target/keep.txt\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        keep = keeps.write_file(os.path.join(target, "keep.txt"), "unignored source\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(target.lstrip("/"), plan.get("dirs", []), "plan-rebuildable selected dir with un-ignored negated file")
        rid = self.e.write_planned_rebuildable([target])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(keep), f"deleted un-ignored file {keep}")

    def test_colon_prefixed_dir_with_tracked_file_is_not_deleted(self):
        """A tracked file under :foo/target must not be bypassed by git ls-files pathspec magic parsing."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-colon"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, ":foo", "target")
        tracked = keeps.write_file(os.path.join(target, "tracked.rs"), "keep me\n")
        self.e.git(["add", "-f", "--", ":(literal):foo/target/tracked.rs"], cwd=repo)
        self.e.git(["commit", "-m", "track colon path"], cwd=repo)
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertNotIn(target.lstrip("/"), plan.get("dirs", []), "plan-rebuildable selected :foo/target holding a tracked file")
        rid = self.e.write_planned_rebuildable([target])
        rc, _, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(tracked), f"deleted Git-tracked file {tracked}")

    def test_clean_linked_worktree_without_worktree_config_still_prunes(self):
        """A clean linked worktree with default Git config (no extensions.worktreeConfig) must still be prunable."""
        main = self.e.init_repo(os.path.join(self.e.tmp, "main-clean"))
        keeps.write_file(os.path.join(main, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=main)
        self.e.git(["commit", "-m", "ignore"], cwd=main)
        wt = os.path.join(self.e.work, "ws-clean-wt")
        self.e.git(["worktree", "add", "-b", "br", wt], cwd=main)
        target = os.path.join(wt, "target")
        out = keeps.write_file(os.path.join(target, "a.o"), "build\n")
        keeps.set_dir_old(wt)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertEqual(plan.get("dirs"), [target.lstrip("/")], "clean linked worktree target was wrongly skipped")
        rc, _, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(out))

    def test_clean_repo_trailing_space_name_still_prunes(self):
        """A clean repo directory ending in a space must still have its ignored target/ planned and pruned."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-space", "repo "))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        out = keeps.write_file(os.path.join(target, "a.o"), "build\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertEqual(plan.get("dirs"), [target.lstrip("/")], "repo name with trailing space was wrongly skipped")
        rc, _, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(out))

    def test_rebuildable_cut_mid_quarantine_rerun_does_not_miscount_absent(self):
        """Re-running prune-rebuildable after a cut leaves files in .ap-archive-reclaim-* must not close them as already_absent."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-qcut"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        keeps.write_file(os.path.join(target, "a.o"), "aaa\n")
        keeps.write_file(os.path.join(target, "b.o"), "bbb\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        qdir = os.path.join(repo, ".ap-archive-reclaim-99999-0")
        os.rename(target, qdir)
        os.unlink(os.path.join(qdir, "a.o"))

        rc, rec, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        b_left = os.path.exists(os.path.join(qdir, "b.o"))
        self.assertFalse(b_left and rec.get("already_absent") == 2,
                         "b.o stayed orphaned in quarantine dir while record closed with already_absent=2")

    def test_rebuildable_nested_git_counted_as_kept_protected(self):
        """A nested .git inside target/ appearing between plan and prune must count in kept_protected."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-ngit"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        f = keeps.write_file(os.path.join(target, "a.o"), "aaa\n")
        keeps.set_dir_old(repo)
        rid = self.e.write_planned_rebuildable([target])
        os.makedirs(os.path.join(target, "sub", ".git"))

        rc, rec, err = self.e.prune_record(rid, cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertTrue(os.path.exists(f))
        self.assertEqual(rec.get("kept_protected"), 1, f"expected kept_protected=1, got {rec}")

    def test_cut_quarantine_committed_is_kept(self):
        """A cut quarantine whose directory was committed in Git must be renamed back and kept protected."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-qcommit"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        keeps.write_file(os.path.join(target, "a.o"), "aaa\n")
        b = keeps.write_file(os.path.join(target, "b.o"), "bbb\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.e.git(["add", "-f", "target/b.o"], cwd=repo)
        self.e.git(["commit", "-m", "commit target/b.o"], cwd=repo)
        qdir = os.path.join(repo, ".ap-archive-reclaim-99999-0")
        os.rename(target, qdir)
        os.unlink(os.path.join(qdir, "a.o"))

        rc, rec, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(qdir))
        self.assertTrue(os.path.exists(b), f"deleted committed file restored from quarantine: {rec}")
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("already_absent"), 1, rec)
        self.assertEqual(rec.get("kept_protected"), 1, rec)

    def test_cut_quarantine_clean_is_finished(self):
        """A clean cut quarantine is renamed back, judged by the normal path, and finished."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-qclean"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        keeps.write_file(os.path.join(target, "a.o"), "aaa\n")
        b = keeps.write_file(os.path.join(target, "b.o"), "bbb\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        qdir = os.path.join(repo, ".ap-archive-reclaim-99999-0")
        os.rename(target, qdir)
        os.unlink(os.path.join(qdir, "a.o"))

        rc, rec, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(qdir))
        self.assertFalse(os.path.exists(b))
        self.assertFalse(os.path.exists(target))
        self.assertEqual(rec.get("deleted"), 1, rec)
        self.assertEqual(rec.get("already_absent"), 1, rec)

    def test_cut_quarantine_outside_repo_is_kept(self):
        """A cut quarantine outside a repository must be renamed back and kept protected."""
        import shutil
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-qout"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "target/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        target = os.path.join(repo, "target")
        a = keeps.write_file(os.path.join(target, "a.o"), "aaa\n")
        b = keeps.write_file(os.path.join(target, "b.o"), "bbb\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        qdir = os.path.join(repo, ".ap-archive-reclaim-99999-0")
        os.rename(target, qdir)
        shutil.rmtree(os.path.join(repo, ".git"))

        rc, rec, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(qdir))
        self.assertTrue(os.path.exists(a))
        self.assertTrue(os.path.exists(b))
        self.assertEqual(rec.get("deleted"), 0, rec)
        self.assertEqual(rec.get("kept_protected"), 2, rec)

    def test_protected_package_name_inside_node_modules_pruned(self):
        """A package named phone inside an ignored node_modules directory is planned and pruned."""
        repo = self.e.init_repo(os.path.join(self.e.work, "ws-nm"))
        keeps.write_file(os.path.join(repo, ".gitignore"), "node_modules/\n")
        self.e.git(["add", ".gitignore"], cwd=repo)
        self.e.git(["commit", "-m", "ignore"], cwd=repo)
        nm = os.path.join(repo, "node_modules")
        pkg = keeps.write_file(os.path.join(nm, "phone", "index.js"), "module.exports = {};\n")
        keeps.set_dir_old(repo)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertEqual(plan.get("dirs"), [nm.lstrip("/")], plan)
        rc, rec, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertFalse(os.path.exists(pkg))
        self.assertEqual(rec.get("deleted"), 1, rec)
        self.assertEqual(rec.get("kept_protected"), 0, rec)

    def test_cut_quarantine_with_cwd_process_is_kept_and_neighbor_finished(self):
        """A process whose cwd is the quarantine dir before rename-back is seen under the original name after."""
        import subprocess
        repo_busy = self.e.init_repo(os.path.join(self.e.work, "ws-qbusy"))
        repo_ok = self.e.init_repo(os.path.join(self.e.work, "ws-qok"))
        for r in (repo_busy, repo_ok):
            keeps.write_file(os.path.join(r, ".gitignore"), "target/\n")
            self.e.git(["add", ".gitignore"], cwd=r)
            self.e.git(["commit", "-m", "ignore"], cwd=r)
        t_busy = os.path.join(repo_busy, "target")
        ba = keeps.write_file(os.path.join(t_busy, "a.o"), "aaa\n")
        bb = keeps.write_file(os.path.join(t_busy, "b.o"), "bbb\n")
        t_ok = os.path.join(repo_ok, "target")
        oa = keeps.write_file(os.path.join(t_ok, "a.o"), "aaa\n")
        ob = keeps.write_file(os.path.join(t_ok, "b.o"), "bbb\n")
        keeps.set_dir_old(repo_busy)
        keeps.set_dir_old(repo_ok)

        rc, plan, err = self.e.run("plan-rebuildable")
        self.assertEqual(rc, 0, err)
        self.assertEqual(sorted(plan.get("dirs", [])), sorted([t_busy.lstrip("/"), t_ok.lstrip("/")]), plan)

        q_busy = os.path.join(repo_busy, ".ap-archive-reclaim-99999-0")
        q_ok = os.path.join(repo_ok, ".ap-archive-reclaim-99999-0")
        os.rename(t_busy, q_busy)
        os.rename(t_ok, q_ok)
        os.unlink(os.path.join(q_ok, "a.o"))

        child = subprocess.Popen(
            ["sleep", "60"], cwd=q_busy,
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            close_fds=True,
        )
        try:
            os.symlink(f"/proc/{child.pid}", os.path.join(self.e.proc, str(child.pid)))
            self.assertEqual(os.readlink(os.path.join(self.e.proc, str(child.pid), "cwd")), q_busy)
            rc, rec, err = self.e.prune_record(plan["id"], cls="rebuildable", verb="prune-rebuildable")
            self.assertEqual(rc, 0, err)
            self.assertEqual(os.readlink(os.path.join(self.e.proc, str(child.pid), "cwd")), t_busy)
        finally:
            child.terminate()
            child.wait(timeout=10)

        self.assertFalse(os.path.exists(q_busy))
        self.assertTrue(os.path.exists(ba), f"deleted file in busy restored quarantine: {rec}")
        self.assertTrue(os.path.exists(bb), f"deleted file in busy restored quarantine: {rec}")
        self.assertFalse(os.path.exists(q_ok))
        self.assertFalse(os.path.exists(t_ok))
        self.assertFalse(os.path.exists(oa))
        self.assertFalse(os.path.exists(ob))
        self.assertEqual(rec.get("deleted"), 1, rec)
        self.assertEqual(rec.get("already_absent"), 1, rec)
        self.assertEqual(rec.get("kept_with_session"), 2, rec)


if __name__ == "__main__":
    unittest.main()
