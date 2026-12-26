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


def _git(repo, *args):
    subprocess.run(["git", "-C", repo, *args], check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)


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
        # Relative manifest path under default private root (with AP_ARCHIVE_PRIVATE unset).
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
        # Non-repo git failure and timeout fail closed.
        with mock.patch.object(ap_archive.subprocess, "run", return_value=mock.Mock(returncode=128, stdout=b"", stderr=b"fatal: dubious ownership")):
            self.assertTrue(ap_archive.repo_protected(ok_repo))
        with mock.patch.object(ap_archive.subprocess, "run", side_effect=subprocess.TimeoutExpired("git", 30)):
            self.assertTrue(ap_archive.repo_protected(ok_repo))

    def test_rule_2_session_protected(self):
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
            return rows

        # Valid session (plain dir and non-protected repo).
        self.assertFalse(ap_archive.session_protected(make_sess("ok1", [json.dumps({"cwd": self.plain})])))
        self.assertFalse(ap_archive.session_protected(make_sess("ok2", [json.dumps({"meta": {"cwd": repo_ok}})])))
        # Row path protected by N.
        self.assertTrue(ap_archive.session_protected(make_sess("n1", [json.dumps({"cwd": self.plain})], extra_rows=["phone.txt"])))
        # Missing cwd, invalid JSON, non-absolute, non-string, missing dir, file instead of dir.
        self.assertTrue(ap_archive.session_protected(make_sess("nocwd", [json.dumps({"a": 1})])))
        self.assertTrue(ap_archive.session_protected(make_sess("empty", [])))
        self.assertTrue(ap_archive.session_protected(make_sess("badjson", ["{not json"])))
        self.assertTrue(ap_archive.session_protected(make_sess("rel", [json.dumps({"cwd": "rel/path"})])))
        self.assertTrue(ap_archive.session_protected(make_sess("num", [json.dumps({"cwd": 123})])))
        self.assertTrue(ap_archive.session_protected(make_sess("obj", [json.dumps({"cwd": {"cwd": self.plain}})])))
        self.assertFalse(ap_archive.session_protected(make_sess("miss", [json.dumps({"cwd": os.path.join(self.base, "gone")})])))
        reg = os.path.join(self.base, "afile")
        with open(reg, "w") as f:
            f.write("f")
        self.assertTrue(ap_archive.session_protected(make_sess("filecwd", [json.dumps({"cwd": reg})])))
        # Nested dict/list cwd, duplicate cwd key, nested .jsonl, protected repo cwd, missing .jsonl.
        self.assertTrue(ap_archive.session_protected(make_sess("deep", [json.dumps({"a": [{"cwd": self.priv}]})])))
        dup_line = f'{{"cwd":"{self.plain}","cwd":"{self.priv}"}}'
        self.assertTrue(ap_archive.session_protected(make_sess("dup", [dup_line])))
        self.assertTrue(ap_archive.session_protected(make_sess("njson", [json.dumps({"cwd": self.plain})], nested_jsonl=json.dumps({"cwd": repo_bad}))))
        self.assertTrue(ap_archive.session_protected(make_sess("brepo", [json.dumps({"cwd": repo_bad})])))
        gone_rows = make_sess("gonejl", [json.dumps({"cwd": self.plain})])
        os.remove("/" + gone_rows[0]["path"])
        self.assertTrue(ap_archive.session_protected(gone_rows))

    def test_rule_3_build_output_same_task_dir_and_no_outside(self):
        # Outside Git -> rejected.
        outside = os.path.join(self.work, "ws-plain", "target")
        _write_old(os.path.join(outside, "a.o"))
        self.assertFalse(ap_archive.git_dir_ignored_or_outside(outside))
        # Valid repo inside same task dir, ignored, untracked, clean config -> accepted.
        good = os.path.join(self.work, "ws-ok", "repo")
        _init_repo(good, ignore="target/")
        good_t = os.path.join(good, "target")
        _write_old(os.path.join(good_t, "a.o"))
        self.assertTrue(ap_archive.git_dir_ignored_or_outside(good_t))
        # Protected repo (P) -> rejected.
        bad_repo = os.path.join(self.work, "ws-badrepo", "repo")
        _init_repo(bad_repo, ignore="target/", remote_url="https://example.com/edu.git")
        bad_t = os.path.join(bad_repo, "target")
        _write_old(os.path.join(bad_t, "a.o"))
        self.assertFalse(ap_archive.git_dir_ignored_or_outside(bad_t))
        # Protected name (N) -> rejected.
        edu_repo = os.path.join(self.work, "ws-phone", "repo")
        _init_repo(edu_repo, ignore="target/")
        edu_t = os.path.join(edu_repo, "target")
        _write_old(os.path.join(edu_t, "a.o"))
        self.assertFalse(ap_archive.git_dir_ignored_or_outside(edu_t))
        # Repo rooted at work_root itself (top outside task dir) -> rejected.
        _init_repo(self.work, ignore="target/")
        top_t = os.path.join(self.work, "ws-sub", "target")
        _write_old(os.path.join(top_t, "a.o"))
        self.assertFalse(ap_archive.git_dir_ignored_or_outside(top_t))

    def test_kept_protected_counts_and_not_sent_to_store(self):
        state_dir = os.path.join(self.base, "state")
        os.makedirs(state_dir, mode=0o700)
        with open(os.path.join(state_dir, "held-paths.json"), "w") as f:
            json.dump({"schema_version": 1, "held": []}, f)
        os.chmod(os.path.join(state_dir, "held-paths.json"), 0o600)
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

    def test_rule_3_prune_rebuildable_keeps_protected_after_plan(self):
        state_dir = os.path.join(self.base, "rb-state")
        os.makedirs(state_dir, mode=0o700)
        proc_dir = os.path.join(self.base, "rb-proc")
        os.makedirs(proc_dir)
        block = os.path.join(self.base, "build.lock")
        with open(block, "w"):
            pass
        repo = os.path.join(self.work, "ws-rb", "repo")
        _init_repo(repo, ignore="target/")
        row = _write_old(os.path.join(repo, "target", "a.o"), b"obj")
        man = (ap_archive.dumps(row) + "\n").encode()
        sha = hashlib.sha256(man).hexdigest()
        rid = "rebuildable-older-3d-20261211T140000Z-" + sha[:8]
        with gzip.open(os.path.join(state_dir, f"{rid}.manifest.gz"), "wb") as gz:
            gz.write(man)
        rec = {
            "id": rid, "class": "rebuildable", "cutoff": "2026-12-08T14:00:00Z",
            "work_root": self.work, "dirs": [ap_archive.rel(os.path.join(repo, "target"))],
            "state": "planned", "sha256": sha,
        }
        with open(os.path.join(state_dir, "log.jsonl"), "w") as f:
            f.write(ap_archive.dumps(rec) + "\n")
        # Between plan and prune, repository config gains a protected word (P).
        _git(repo, "remote", "add", "origin", "https://example.com/academy.git")
        word_id = {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "w-rb"}
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_STATE": state_dir, "AP_ARCHIVE_PROC": proc_dir, "AP_BUILD_LOCK": block}, clear=False):
            with mock.patch.object(ap_archive, "find_word", return_value=(word_id, {"status": "granted", "act_class": "deletion", "target": f"ap-archive:rebuildable:{rid}"}, 56)), \
                 mock.patch.object(ap_archive, "ont_read", return_value={"valid": True}), \
                 mock.patch.object(ap_archive, "task_dir_exclusions", return_value={"excluded_dirs": set(), "effects": [], "unresolved_holds": []}), \
                 mock.patch.object(ap_archive, "use_word", side_effect=lambda _s, r, _sess, schema_ver=None: dict(r, state="closed")):
                res = ap_archive.do_prune_rebuildable(rid, {"--owner-word": "w-rb", "--client": "c", "--agent": "a", "--session": "s"})
        self.assertEqual(res["deleted"], 0)
        self.assertEqual(res["kept_protected"], 1)
        self.assertTrue(os.path.exists(os.path.join(repo, "target", "a.o")))


if __name__ == "__main__":
    unittest.main()
