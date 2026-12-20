"""Wave 19A hermetic tests for scripts/ap-local-hygiene (specs/ap/hygiene.md, Opus R2 MF-4)."""
from __future__ import annotations

import datetime as dt
import importlib.machinery
import importlib.util
import json
import os
import shutil
import stat
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPTS = REPO / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import ap_storage_denylist  # noqa: E402


def _load_hygiene():
    path = SCRIPTS / "ap-local-hygiene"
    loader = importlib.machinery.SourceFileLoader("ap_local_hygiene", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


class ApLocalHygieneTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="w19a-hyg-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.mod = _load_hygiene()
        self.state = self.tmp / "state"
        self.state.mkdir(mode=0o700)
        self.tmp_root = self.tmp / "fake-tmp"
        self.tmp_root.mkdir()
        self.proc = self.tmp / "fake-proc"
        self.proc.mkdir()
        (self.proc / "locks").write_text("")
        self.build_lock = self.tmp / "build.lock"
        self.build_lock.write_text("")
        self.manifest = self.tmp / "protected-worktrees.json"
        self.manifest.write_text(json.dumps({"schema_version": 1, "paths": []}))
        self.pstate = ap_storage_denylist.build_protected_state(manifest_path=str(self.manifest), require_manifest=True)
        # Choose a synthetic "now" 48h in the future so freshly created files (ctime == real now) are >24h old.
        self.future_now = dt.datetime.now(dt.timezone.utc) + dt.timedelta(hours=48)
        self.future_now_ns = int(self.future_now.timestamp()) * 10**9
        self.cache_future_ns = int((dt.datetime.now(dt.timezone.utc) + dt.timedelta(days=10)).timestamp()) * 10**9

    # spec: specs/ap/hygiene.md#H4
    # MF-4: .git inside /tmp/tmp.* (as dir OR file) MUST be preserved (contains_git)
    def test_tmp_contains_git_dir_and_file_preserved(self):
        git_dir = self.tmp_root / "tmp.GitDir12"
        (git_dir / "nested" / ".git").mkdir(parents=True)
        (git_dir / "nested" / "work.txt").write_text("uncommitted")

        git_file = self.tmp_root / "tmp.GitFile1"
        git_file.mkdir()
        (git_file / ".git").write_text("gitdir: /somewhere/else\n")

        plain = self.tmp_root / "tmp.Clean123"
        plain.mkdir()
        (plain / "scratch.bin").write_bytes(b"X" * 100)

        res = self.mod.run_tmp_hygiene(
            str(self.tmp_root), self.future_now_ns, set(), [], None,
            str(self.build_lock), str(self.proc), self.pstate, enforce=True, allow_non_sticky=True,
        )
        self.assertTrue(git_dir.exists(), ".git directory inside /tmp/tmp.* MUST be preserved")
        self.assertTrue(git_file.exists(), ".git file (worktree) inside /tmp/tmp.* MUST be preserved")
        self.assertFalse(plain.exists(), "clean stale /tmp/tmp.* should be reclaimed in enforce mode")
        self.assertEqual(res["skipped_reasons"].get("contains_git"), 2)
        self.assertEqual(res["deleted_dirs"], 1)
        self.assertEqual(res["bytes_freed"], 100)

    # spec: specs/ap/hygiene.md#H5
    # MF-4: EACCES reading /proc/<pid>/environ MUST fail closed (preserve everything)
    def test_proc_environ_eacces_fail_closed(self):
        plain = self.tmp_root / "tmp.KeepEacc"
        plain.mkdir()
        (plain / "data.bin").write_bytes(b"12345")
        pdir = self.proc / "99999"
        pdir.mkdir()
        env_path = pdir / "environ"
        env_path.write_bytes(b"FOO=bar\0")
        (pdir / "cmdline").write_bytes(b"python\0")

        real_open = open

        def eacces_open(path, *args, **kwargs):
            if str(path) == str(env_path):
                raise PermissionError(13, "Permission denied")
            return real_open(path, *args, **kwargs)

        with mock.patch("builtins.open", side_effect=eacces_open):
            inodes, tokens, proc_err = self.mod.collect_proc_snapshot(str(self.proc))
        self.assertEqual(proc_err, "proc_eacces")

        res = self.mod.run_tmp_hygiene(
            str(self.tmp_root), self.future_now_ns, inodes, tokens, proc_err,
            str(self.build_lock), str(self.proc), self.pstate, enforce=True, allow_non_sticky=True,
        )
        self.assertTrue(plain.exists(), "EACCES on /proc/<pid>/environ MUST fail closed")
        self.assertEqual(res["deleted_dirs"], 0)
        self.assertEqual(res["skipped_reasons"].get("proc_eacces"), 1)

    # spec: specs/ap/hygiene.md#H3
    # H3: corpus-build-v2-* preserved and ctime gate enforced
    def test_corpus_build_preserved_and_ctime_gate(self):
        corpus = self.tmp_root / "corpus-build-v2-20261219"
        corpus.mkdir()
        (corpus / "data").write_bytes(b"keep")
        recent = self.tmp_root / "tmp.FreshCtm"
        recent.mkdir()
        (recent / "f").write_bytes(b"keep")
        # Backdate mtime to >24h, leave ctime at real now (so real_now + 1h < 24h age by ctime!)
        old_ts = (dt.datetime.now(dt.timezone.utc) - dt.timedelta(days=3)).timestamp()
        os.utime(recent / "f", (old_ts, old_ts))
        os.utime(recent, (old_ts, old_ts))
        now_1h_ns = int((dt.datetime.now(dt.timezone.utc) + dt.timedelta(hours=1)).timestamp()) * 10**9

        res = self.mod.run_tmp_hygiene(
            str(self.tmp_root), now_1h_ns, set(), [], None,
            str(self.build_lock), str(self.proc), self.pstate, enforce=True, allow_non_sticky=True,
        )
        self.assertTrue(corpus.exists())
        self.assertTrue(recent.exists())
        self.assertEqual(res["skipped_reasons"].get("protected_tmp_denylist"), 1)
        self.assertEqual(res["skipped_reasons"].get("too_recent"), 1)

    # spec: specs/ap/hygiene.md#H6
    # H6: read-only /proc/locks probe blocks ap-check.* without calling flock
    def test_readonly_proc_locks_skips_ap_check(self):
        chk = self.tmp_root / "ap-check.run1"
        chk.mkdir()
        (chk / "out.txt").write_bytes(b"abc")
        st = os.lstat(self.build_lock)
        maj = os.major(st.st_dev)
        mnr = os.minor(st.st_dev)
        (self.proc / "locks").write_text(f"1: FLOCK ADVISORY WRITE 123 {maj:02x}:{mnr:02x}:{st.st_ino} 0 EOF\n")

        res = self.mod.run_tmp_hygiene(
            str(self.tmp_root), self.future_now_ns, set(), [], None,
            str(self.build_lock), str(self.proc), self.pstate, enforce=True, allow_non_sticky=True,
        )
        self.assertTrue(chk.exists())
        self.assertEqual(res["skipped_reasons"].get("build_busy"), 1)

    # spec: specs/ap/hygiene.md#H7
    # H7: _npx completely excluded; .bun/install/cache deletes ONLY whole package dirs where ALL files have st_nlink == 1
    def test_bun_cache_whole_pkg_single_link_and_npx_excluded(self):
        bun_cache = self.tmp / "bun" / "install" / "cache"
        clean_pkg = bun_cache / "clean-pkg@1.0.0"
        clean_pkg.mkdir(parents=True)
        (clean_pkg / "index.js").write_bytes(b"clean" * 10)

        hl_pkg = bun_cache / "hl-pkg@1.0.0"
        hl_pkg.mkdir(parents=True)
        hf = hl_pkg / "linked.js"
        hf.write_bytes(b"linked")
        os.link(hf, self.tmp / "external-link.js")

        npx_dir = self.tmp / "npm" / "_npx"
        npx_dir.mkdir(parents=True)
        (npx_dir / "mcp.js").write_bytes(b"keep")

        bres = self.mod.run_bun_cache_hygiene(
            [str(bun_cache), str(npx_dir)], self.cache_future_ns, set(), [], None, self.pstate, enforce=True,
        )
        self.assertFalse(clean_pkg.exists())
        self.assertTrue(hl_pkg.exists())
        self.assertTrue(npx_dir.exists())
        self.assertEqual(bres["deleted_pkgs"], 1)
        self.assertEqual(bres["skipped_reasons"].get("hardlink_in_cache"), 1)
        self.assertEqual(bres["skipped_reasons"].get("protected_npx"), 1)

        nres = self.mod.run_npm_cache_hygiene([str(npx_dir)], self.cache_future_ns, enforce=False)
        self.assertEqual(nres["roots_present"], 0)
        self.assertEqual(nres["skipped_reasons"].get("protected_npx"), 1)

        # Regression (Opus PR R1 MF-2): npm cache verify receives parent dir of _cacache, never _cacache itself!
        npm_parent = self.tmp / "fake-npm-home"
        cacache = npm_parent / "_cacache"
        cacache.mkdir(parents=True)
        calls = []
        def fake_run(cmd, **kwargs):
            calls.append(cmd)
            return mock.MagicMock(returncode=0)
        with mock.patch("shutil.which", return_value="/usr/bin/npm"), \
             mock.patch("subprocess.run", side_effect=fake_run):
            nres2 = self.mod.run_npm_cache_hygiene([str(cacache)], self.cache_future_ns, enforce=True)
        self.assertEqual(nres2["verify_runs"], 1)
        self.assertEqual(calls[0][1:5], ["cache", "verify", "--cache", str(npm_parent)])
        self.assertIn("--logs-dir", calls[0])

    # spec: specs/ap/hygiene.md#H1
    # spec: specs/ap/hygiene.md#H9
    # H1 / H9: dry-run zero deletions, metadata-only hygiene-last.json (no paths/PII), record_service_pass payload
    def test_dry_run_status_metadata_only_and_service_pass(self):
        target = self.tmp_root / "tmp.DryRun12"
        target.mkdir()
        (target / "secret_name_xyz.txt").write_bytes(b"abcd")
        fake_ont = self.tmp / "fake-ont"
        captured = self.tmp / "ont-cap.json"
        fake_ont.write_text(
            "#!/usr/bin/env python3\n"
            "import json, sys\n"
            "data = json.loads(sys.stdin.read())\n"
            f"open({str(captured)!r}, 'w').write(json.dumps(data))\n"
            "print(json.dumps({'status': 'ok', 'result': {'outcome': 'applied'}}))\n"
        )
        os.chmod(fake_ont, 0o755)

        env = {
            "AP_HYGIENE_NOW": self.future_now.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "AP_HYGIENE_RECORD": "1",
            "AP_HYGIENE_ONT_BIN": str(fake_ont),
        }
        empty_bun = self.tmp / "empty-bun"
        empty_npm = self.tmp / "empty-npm"
        empty_bun.mkdir()
        empty_npm.mkdir()
        with mock.patch.dict(os.environ, env, clear=False):
            rc = self.mod.main([
                "--dry-run",
                "--state", str(self.state),
                "--tmp-root", str(self.tmp_root),
                "--proc-root", str(self.proc),
                "--build-lock", str(self.build_lock),
                "--protected-manifest", str(self.manifest),
                "--bun-cache", str(empty_bun),
                "--npm-cache", str(empty_npm),
                "--allow-non-sticky-tmp",
            ])
        self.assertEqual(rc, 0)
        self.assertTrue(target.exists(), "dry-run MUST NOT delete anything")
        status_file = self.state / "hygiene-last.json"
        self.assertEqual(stat.S_IMODE(status_file.lstat().st_mode), 0o644)
        raw = status_file.read_text()
        self.assertNotIn("secret_name_xyz", raw)
        self.assertNotIn(str(self.tmp_root), raw)
        obj = json.loads(raw)
        self.assertEqual(obj["mode"], "dry_run")
        self.assertEqual(obj["total_bytes_freed"], 0)
        self.assertEqual(obj["tmp"]["eligible_bytes"], 4)
        self.assertTrue(obj["store_recorded"])
        cap = json.loads(captured.read_text())
        self.assertEqual(cap["action_type"], "record_service_pass")
        self.assertEqual(cap["parameters"]["service"], "ap-local-hygiene.service")
        self.assertEqual(cap["parameters"]["host"]["native_key"], "local")


if __name__ == "__main__":
    unittest.main()
