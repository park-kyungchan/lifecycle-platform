#!/usr/bin/env python3
"""scripts/ap-archive: request ids stay unique within 64 bytes, and use_word fails closed on an unread state."""
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import subprocess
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


_REAL_RUN = subprocess.run


def _git(repo, *args):
    _REAL_RUN(["git", "-C", repo, *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


def _init_repo(path, ignore=None, remote_url=None):
    os.makedirs(path, exist_ok=True)
    _git(path, "init", "-q", "-b", "main")
    _git(path, "config", "user.name", "t")
    _git(path, "config", "user.email", "t@example.com")
    if ignore is not None:
        with open(os.path.join(path, ".gitignore"), "w") as f:
            f.write(ignore + "\n")
        _git(path, "add", ".gitignore")
        _git(path, "commit", "-q", "-m", "init")
    if remote_url is not None:
        _git(path, "remote", "add", "origin", remote_url)


def _write_old(path, data=b"x", age_s=10 * 86400):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    with open(path, "wb") as f:
        f.write(data)
    ts = os.path.getmtime(path) - age_s
    os.utime(path, (ts, ts))
    st = os.lstat(path)
    return {"path": ap_archive.rel(path), "size": st.st_size, "mtime_ns": st.st_mtime_ns, "sha256": hashlib.sha256(data).hexdigest()}


class ProtectionRulesTest(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.base = self.tmp.name
        self.priv = os.path.join(self.base, "priv")
        self.work = os.path.join(self.base, "work")
        self.plain = os.path.join(self.base, "plain")
        os.makedirs(self.priv)
        os.makedirs(self.work)
        os.makedirs(self.plain)
        self.env = mock.patch.dict(os.environ, {
            "AP_ARCHIVE_PRIVATE": self.priv,
            "AP_ARCHIVE_WORK": self.work,
        }, clear=False)
        self.env.start()

    def tearDown(self):
        self.env.stop()
        self.tmp.cleanup()

    def test_rule_n_names_and_private_root(self):
        for bad in (
            "/tmp/ws-Edu_2/a",
            "/tmp/academy-platform.git/HEAD",
            "/tmp/-root-workspace-work-edu-lessons/x",
            "/tmp/phone-app/f",
            "/tmp/ACAD/f",
            "/tmp/education/f",
            self.priv,
            os.path.join(self.priv, "sub/secret"),
            "",
            None,
        ):
            self.assertTrue(ap_archive.name_protected(bad), f"expected protected: {bad!r}")
        for good in (
            "/tmp/ws-reduce/a",
            "/tmp/telephone/b",
            os.path.join(self.base, "priv2/x"),
            os.path.join(self.plain, "ok.txt"),
        ):
            self.assertFalse(ap_archive.name_protected(good), f"expected unprotected: {good!r}")
        # Symlink pointing into AP_ARCHIVE_PRIVATE is protected.
        link = os.path.join(self.base, "link-to-priv")
        os.symlink(self.priv, link)
        self.assertTrue(ap_archive.name_protected(os.path.join(link, "x")))
        # Relative manifest path under default private root (with AP_ARCHIVE_PRIVATE unset or set to another dir).
        self.assertTrue(ap_archive.name_protected("/root/workspace/private/secret"))
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_PRIVATE": ""}, clear=False):
            self.assertTrue(ap_archive.name_protected("root/workspace/private/secret"))

    def test_rule_g_repositories_and_unreadable(self):
        clean = os.path.join(self.base, "clean")
        _write_old(os.path.join(clean, "a/b.txt"))
        self.assertFalse(ap_archive.dir_has_repo(clean))
        # Partial bare-like dir missing refs is not a repo.
        os.makedirs(os.path.join(clean, "HEAD"))
        os.makedirs(os.path.join(clean, "objects"))
        self.assertFalse(ap_archive.dir_has_repo(clean))
        # .git directory, file, and broken symlink.
        for kind in ("dir", "file", "broken_link"):
            d = os.path.join(self.base, f"g-{kind}")
            os.makedirs(os.path.join(d, "sub"))
            gp = os.path.join(d, "sub", ".git")
            if kind == "dir":
                os.makedirs(gp)
            elif kind == "file":
                with open(gp, "w") as f:
                    f.write("gitdir: /nonexistent\n")
            else:
                os.symlink("/nonexistent/target", gp)
            self.assertTrue(ap_archive.dir_has_repo(d), kind)
        # Bare repo entries HEAD, objects, refs.
        bare = os.path.join(self.base, "g-bare")
        for sub in ("HEAD", "objects", "refs"):
            os.makedirs(os.path.join(bare, "nested", sub))
        self.assertTrue(ap_archive.dir_has_repo(bare))
        # Missing, symlink, and unreadable dirs count as repository.
        self.assertTrue(ap_archive.dir_has_repo(os.path.join(self.base, "no-such")))
        slink = os.path.join(self.base, "g-link")
        os.symlink(clean, slink)
        self.assertTrue(ap_archive.dir_has_repo(slink))
        with mock.patch.object(ap_archive, "lsdir", return_value=None):
            self.assertTrue(ap_archive.dir_has_repo(clean))

    def test_rule_p_repo_protected_and_env_isolation(self):
        orig_run = ap_archive.subprocess.run
        git_timeouts = []

        def check_run(cmd, *args, **kwargs):
            if cmd and cmd[0] == "git":
                git_timeouts.append(kwargs.get("timeout"))
            return orig_run(cmd, *args, **kwargs)

        with mock.patch.object(ap_archive.subprocess, "run", side_effect=check_run):
            # Non-repo dir with no .git up to /.
            self.assertFalse(ap_archive.repo_protected(self.plain))
            # Orphaned .git file with nonexistent gitdir is protected.
            orphan = os.path.join(self.base, "orphan")
            os.makedirs(orphan)
            with open(os.path.join(orphan, ".git"), "w") as f:
                f.write("gitdir: /nonexistent/dir\n")
            self.assertTrue(ap_archive.repo_protected(orphan))
            # Clean repo is NOT protected even when global gitconfig and GIT_* env vars hold protected words.
            ok_repo = os.path.join(self.base, "ok-repo")
            _init_repo(ok_repo, remote_url="https://example.com/ws-reduce.git")
            fake_home = os.path.join(self.base, "fake-home")
            os.makedirs(fake_home)
            gcfg = os.path.join(fake_home, ".gitconfig")
            with open(gcfg, "w") as f:
                f.write("[user]\n\tname = edu-global\n")
            with mock.patch.dict(os.environ, {"HOME": fake_home, "GIT_CONFIG_GLOBAL": gcfg, "GIT_DIR": orphan}, clear=False):
                self.assertFalse(ap_archive.repo_protected(ok_repo))
            # Protected word in local config value and key.
            bad_val = os.path.join(self.base, "bad-val")
            _init_repo(bad_val, remote_url="https://example.com/academy-platform.git")
            self.assertTrue(ap_archive.repo_protected(bad_val))
            # Remote name does not protect; url.<base>.insteadof base does.
            bad_key = os.path.join(self.base, "bad-key")
            _init_repo(bad_key)
            _git(bad_key, "config", "remote.phone.url", "https://example.com/clean.git")
            self.assertFalse(ap_archive.repo_protected(bad_key))
            _git(bad_key, "config", "url.https://example.com/phone/.insteadof", "p:")
            self.assertTrue(ap_archive.repo_protected(bad_key))
            # Protected word via include.path.
            inc_repo = os.path.join(self.base, "inc-repo")
            _init_repo(inc_repo)
            inc_file = os.path.join(self.base, "extra.cfg")
            with open(inc_file, "w") as f:
                f.write('[remote "origin"]\n\turl = https://example.com/education.git\n')
            _git(inc_repo, "config", "include.path", inc_file)
            self.assertTrue(ap_archive.repo_protected(inc_repo))
            # Protected word in worktree-specific config; clean worktree config passes; absent config.worktree is not protected.
            wt_main = os.path.join(self.base, "wt-main")
            wt_link = os.path.join(self.base, "wt-link")
            wt_clean = os.path.join(self.base, "wt-clean")
            _init_repo(wt_main, ignore="build/")
            _git(wt_main, "config", "extensions.worktreeConfig", "true")
            _git(wt_main, "worktree", "add", "-q", "-b", "side", wt_link)
            _git(wt_main, "worktree", "add", "-q", "-b", "clean", wt_clean)
            _git(wt_link, "config", "--worktree", "remote.origin.url", "https://example.com/acad.git")
            _git(wt_clean, "config", "--worktree", "remote.origin.url", "https://example.com/reduce.git")
            self.assertFalse(ap_archive.repo_protected(wt_main))  # worktreeConfig=true with absent config.worktree has nothing to read
            self.assertTrue(ap_archive.repo_protected(wt_link))
            self.assertFalse(ap_archive.repo_protected(wt_clean))
            # Protected common dir name.
            edu_common = os.path.join(self.base, "edu-main")
            plain_wt = os.path.join(self.base, "plain-wt")
            _init_repo(edu_common, ignore="build/")
            _git(edu_common, "worktree", "add", "-q", "-b", "side", plain_wt)
            self.assertTrue(ap_archive.repo_protected(plain_wt))
        self.assertTrue(git_timeouts)
        self.assertTrue(all(t == 30 for t in git_timeouts), git_timeouts)
        # Non-repo git failure and timeout fail closed (and assert timeout was given).
        with mock.patch.object(ap_archive.subprocess, "run", return_value=mock.Mock(returncode=128, stdout=b"", stderr=b"fatal: dubious ownership")):
            self.assertTrue(ap_archive.repo_protected(ok_repo))
        with mock.patch.object(ap_archive.subprocess, "run", side_effect=subprocess.TimeoutExpired("git", 30)) as m_run:
            self.assertTrue(ap_archive.repo_protected(ok_repo))
        self.assertTrue(m_run.call_args_list)
        self.assertTrue(all(call.kwargs.get("timeout") == 30 for call in m_run.call_args_list))

    def test_rule_2_judge_session(self):
        repo_bad = os.path.join(self.base, "s-repo-bad")
        _init_repo(repo_bad, remote_url="https://example.com/edu.git")
        repo_ok = os.path.join(self.base, "s-repo-ok")
        _init_repo(repo_ok, remote_url="https://example.com/ws-reduce.git")

        def make_sess(name, lines, extra_rows=(), nested_jsonl=None):
            jl = os.path.join(self.base, name, "s.jsonl")
            data = ("\n".join(lines) + ("\n" if lines else "")).encode()
            rows = [_write_old(jl, data)]
            if nested_jsonl is not None:
                njl = os.path.join(self.base, name, "s", "sub.jsonl")
                rows.append(_write_old(njl, (nested_jsonl + "\n").encode()))
            for relp in extra_rows:
                rows.append(_write_old(os.path.join(self.base, name, "s", relp), b"x"))
            return ap_archive.rel(os.path.join(self.base, name, "s")), rows

        # Valid session (plain dir and non-protected repo).
        k, rs = make_sess("ok1", [json.dumps({"cwd": self.plain})])
        self.assertIsNotNone(ap_archive._judge_session(rs, key=k))
        k, rs = make_sess("ok2", [json.dumps({"meta": {"cwd": repo_ok}})])
        self.assertIsNotNone(ap_archive._judge_session(rs, key=k))
        # Row path protected by N.
        k, rs = make_sess("n1", [json.dumps({"cwd": self.plain})], extra_rows=["phone.txt"])
        self.assertIsNone(ap_archive._judge_session(rs, key=k))
        # Missing cwd, invalid JSON, non-absolute (existing dir from cwd), non-string, missing dir, file instead of dir.
        for tag, lines in (
            ("nocwd", [json.dumps({"a": 1})]),
            ("empty", []),
            ("badjson", ["{not json"]),
        ):
            k, rs = make_sess(tag, lines)
            self.assertIsNone(ap_archive._judge_session(rs, key=k), tag)
        rel_dir = os.path.join(self.plain, "existing-rel")
        os.makedirs(rel_dir, exist_ok=True)
        old_cwd = os.getcwd()
        os.chdir(self.plain)
        try:
            self.assertTrue(os.path.isdir("existing-rel"))
            self.assertFalse(ap_archive.name_protected("existing-rel"))
            k, rs = make_sess("rel", [json.dumps({"cwd": "existing-rel"})])
            self.assertIsNone(ap_archive._judge_session(rs, key=k))
        finally:
            os.chdir(old_cwd)
        for tag, lines in (
            ("num", [json.dumps({"cwd": 123})]),
            ("obj", [json.dumps({"cwd": {"cwd": self.plain}})]),
        ):
            k, rs = make_sess(tag, lines)
            self.assertIsNone(ap_archive._judge_session(rs, key=k), tag)
        # Gone cwd dir: neutral name + neutral nearest parent passes; protected name, repo parent, or link parent keeps.
        k, rs = make_sess("miss", [json.dumps({"cwd": os.path.join(self.base, "gone")})])
        self.assertIsNotNone(ap_archive._judge_session(rs, key=k), "miss")
        k, rs = make_sess("miss_name", [json.dumps({"cwd": os.path.join(self.base, "edu-gone")})])
        self.assertIsNone(ap_archive._judge_session(rs, key=k), "miss_name")
        k, rs = make_sess("miss_repo_par", [json.dumps({"cwd": os.path.join(repo_bad, "gone")})])
        self.assertIsNone(ap_archive._judge_session(rs, key=k), "miss_repo_par")
        link_bad = os.path.join(self.base, "neutral-par-link")
        os.symlink(self.priv, link_bad)
        k, rs = make_sess("miss_link_par", [json.dumps({"cwd": os.path.join(link_bad, "gone")})])
        self.assertIsNone(ap_archive._judge_session(rs, key=k), "miss_link_par")
        reg = os.path.join(self.base, "afile")
        with open(reg, "w") as f:
            f.write("f")
        k, rs = make_sess("filecwd", [json.dumps({"cwd": reg})])
        self.assertIsNone(ap_archive._judge_session(rs, key=k))
        # Nested dict/list cwd, duplicate cwd key, nested .jsonl, protected repo cwd, missing .jsonl.
        k, rs = make_sess("deep", [json.dumps({"a": [{"cwd": self.priv}]})])
        self.assertIsNone(ap_archive._judge_session(rs, key=k))
        dup_line = f'{{"cwd":"{self.plain}","cwd":"{self.priv}"}}'
        k, rs = make_sess("dup", [dup_line])
        self.assertIsNone(ap_archive._judge_session(rs, key=k))
        k, rs = make_sess("njson", [json.dumps({"cwd": self.plain})], nested_jsonl=json.dumps({"cwd": repo_bad}))
        self.assertIsNone(ap_archive._judge_session(rs, key=k))
        k, rs = make_sess("brepo", [json.dumps({"cwd": repo_bad})])
        self.assertIsNone(ap_archive._judge_session(rs, key=k))
        k, gone_rows = make_sess("gonejl", [json.dumps({"cwd": self.plain})])
        os.remove("/" + gone_rows[0]["path"])
        self.assertIsNone(ap_archive._judge_session(gone_rows, key=k))

    def test_kept_protected_counts_and_not_sent_to_store(self):
        state_dir = os.path.join(self.base, "state")
        os.makedirs(state_dir, mode=0o700)
        hp = os.path.join(state_dir, "held-paths.json")
        with open(hp, "w") as f:
            f.write('{"schema_version": 1, "held": []}\n')
        os.chmod(hp, 0o600)
        proc_dir = os.path.join(self.base, "proc")
        os.makedirs(proc_dir)
        # Task dir with clean file, repo dir with 1 present + 1 absent file, and plain-named dir holding a phone file.
        d_clean = _write_old(os.path.join(self.work, "t-clean", "ok.txt"), b"ok")
        d_repo_a = _write_old(os.path.join(self.work, "t-repo", "keep.txt"), b"keep")
        d_repo_b = _write_old(os.path.join(self.work, "t-repo", "gone.txt"), b"gone")
        os.makedirs(os.path.join(self.work, "t-repo", ".git"))
        os.remove(os.path.join(self.work, "t-repo", "gone.txt"))
        d_name = _write_old(os.path.join(self.work, "t-named", "phone.txt"), b"p")
        rows = sorted([d_clean, d_repo_a, d_repo_b, d_name], key=lambda r: r["path"])
        man = "".join(ap_archive.dumps(r) + "\n" for r in rows).encode()
        sha = hashlib.sha256(man).hexdigest()
        rid = "task-dirs-older-7d-20261211T140000Z-" + sha[:8]
        with gzip.open(os.path.join(state_dir, f"{rid}.manifest.gz"), "wb") as gz:
            gz.write(man)
        rec = {
            "id": rid, "class": "task-dirs", "work_root": self.work,
            "state": "restorable", "sha256": sha,
        }
        with open(os.path.join(state_dir, "log.jsonl"), "w") as f:
            f.write(ap_archive.dumps(rec) + "\n")
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "w-1"}
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": state_dir, "AP_ARCHIVE_PROC": proc_dir}, clear=False):
            with mock.patch.object(ap_archive, "find_word", return_value=(word_id, {"status": "granted", "act_class": "deletion", "target": f"ap-archive:task-dirs:{rid}"}, 56)), \
                 mock.patch.object(ap_archive, "ont_read", return_value={"valid": True}), \
                 mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}), \
                 mock.patch.object(ap_archive, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
                res = ap_archive.do_prune(rid, {"--owner-word": "w-1", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(res["deleted"], 1)
        self.assertEqual(res["already_absent"], 1)
        self.assertEqual(res["kept_protected"], 2)
        self.assertNotIn("kept_protected", ap_archive.prune_body_56(res, word_id, "a", "s")["parameters"])
        self.assertNotIn("kept_protected", ap_archive.close_body_56(res, word_id, "a", "s")["parameters"])
        self.assertFalse(os.path.exists(os.path.join(self.work, "t-clean", "ok.txt")))
        self.assertTrue(os.path.exists(os.path.join(self.work, "t-repo", "keep.txt")))
        self.assertTrue(os.path.exists(os.path.join(self.work, "t-named", "phone.txt")))

    def test_legacy_rebuildable_log_line_readable_without_fault(self):
        state_dir = os.path.join(self.base, "legacy-state")
        os.makedirs(state_dir, mode=0o700)
        hp = os.path.join(state_dir, "held-paths.json")
        with open(hp, "w") as f:
            f.write('{"schema_version": 1, "held": []}\n')
        os.chmod(hp, 0o600)
        rid = "rebuildable-older-3d-20261201T000000Z-deadbeef"
        legacy = {
            "id": rid, "class": "rebuildable", "cutoff": "2026-11-28T00:00:00Z",
            "work_root": self.work, "dirs": [ap_archive.rel(os.path.join(self.work, "ws-old", "target"))],
            "count": 1, "files": 1, "bytes": 10, "links_skipped": 0, "unresolved_holds": [],
            "sha256": "0" * 64, "state": "planned",
        }
        with open(os.path.join(state_dir, "log.jsonl"), "w") as f:
            f.write(ap_archive.dumps(legacy) + "\n")
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": state_dir, "AP_ARCHIVE_ROOTS": self.plain}, clear=False):
            recs = ap_archive.State().records()
            self.assertEqual(recs[rid]["class"], "rebuildable")
            self.assertEqual(recs[rid]["state"], "planned")
            plan = ap_archive.do_plan("session-records", ap_archive.now_utc())
            self.assertEqual(plan["class"], "session-records")
            orig_state = ap_archive.State

            def call_unlock(fn, *args):
                held = []

                def make_state():
                    st = orig_state()
                    held.append(st)
                    return st

                with mock.patch.object(ap_archive, "State", side_effect=make_state):
                    try:
                        with self.assertRaises(ap_archive.Stop) as ctx:
                            fn(*args)
                        return ctx.exception
                    finally:
                        for st in held:
                            st.unlock()

            exc = call_unlock(ap_archive.do_prune, rid, {"--owner-word": "w", "--client": "c", "--agent": "a", "--session": "s"})
            self.assertEqual((exc.exit_code, exc.code), (2, "record_not_restorable"))
            exc = call_unlock(ap_archive.do_close, rid, {"--client": "c", "--agent": "a", "--session": "s"})
            self.assertEqual((exc.exit_code, exc.code), (2, "record_not_pruned"))
            with mock.patch.object(ap_archive, "settings", return_value=(None, "r")):
                exc = call_unlock(ap_archive.do_verify, rid)
                self.assertEqual((exc.exit_code, exc.code), (2, "record_not_uploaded"))
            with mock.patch.dict(os.environ, {"AP_ARCHIVE_RECORD": "1"}, clear=False), \
                 mock.patch.object(ap_archive, "ont") as m_ont:
                self.assertEqual(ap_archive.record_offload_archive(legacy), (True, None))
                m_ont.assert_not_called()


if __name__ == "__main__":
    unittest.main()
