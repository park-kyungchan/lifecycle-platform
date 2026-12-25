"""Tests of scripts/ap-live-copy and deploy/ap-live-copy.{service,timer}."""
import hashlib, importlib.machinery, importlib.util, json, os, re, shutil, sqlite3, subprocess, tarfile, tempfile, unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT, DEPLOY = REPO / "scripts" / "ap-live-copy", REPO / "deploy"
FAKE_RCLONE = """#!/usr/bin/env python3
import hashlib, os, shutil, sys
root, cmd = os.environ["FAKE_REMOTE_ROOT"], sys.argv[1]
if cmd == os.environ.get("FAKE_RCLONE_FAIL"): sys.exit(1)
path = lambda s: os.path.join(root, *s.split(":", 1))
if cmd == "copyto": dst = path(sys.argv[3]); os.makedirs(os.path.dirname(dst), exist_ok=True); shutil.copy2(sys.argv[2], dst)
elif cmd == "lsf":
    d = path(sys.argv[-1])
    for n in sorted(os.listdir(d)) if os.path.isdir(d) else ():
        p = os.path.join(d, n)
        if os.path.isfile(p): print(f"{'0'*32 if os.environ.get('FAKE_RCLONE_BAD_MD5') else hashlib.md5(open(p,'rb').read()).hexdigest()};{os.path.getsize(p)};{n}")
elif cmd == "deletefile": os.remove(path(sys.argv[2]))
else: sys.exit(2)
"""
GIT_ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@e.invalid", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@e.invalid"}
sha256 = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
git = lambda cwd, *a: subprocess.run(["git", "-C", str(cwd), *a], check=True, capture_output=True, text=True, env={**os.environ, **GIT_ENV}).stdout.strip()

def load_script():
    loader = importlib.machinery.SourceFileLoader("ap_live_copy", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod

class LiveCopyTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.key_dir = Path(tempfile.mkdtemp(prefix="live-copy-key."))
        cls.gnupg, cls.recipient = cls.key_dir / "gnupg", cls.key_dir / "recipient.asc"; cls.gnupg.mkdir(mode=0o700)
        subprocess.run(["gpg", "--homedir", str(cls.gnupg), "--batch", "--passphrase", "", "--quick-generate-key", "live-copy <t@example.invalid>", "future-default", "default", "never"], check=True, capture_output=True)
        subprocess.run(["gpg", "--homedir", str(cls.gnupg), "--batch", "--armor", "--export", "--output", str(cls.recipient)], check=True, capture_output=True)

    @classmethod
    def tearDownClass(cls) -> None:
        subprocess.run(["gpgconf", "--homedir", str(cls.gnupg), "--kill", "gpg-agent"], capture_output=True); shutil.rmtree(cls.key_dir, ignore_errors=True)

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="live-copy-test.")); self.addCleanup(shutil.rmtree, self.tmp, True)
        self.work, self.repos, self.state, self.remote, self.bin_dir = (self.tmp / d for d in ("work", "repos", "state", "remote", "bin"))
        for d in (self.work, self.repos, self.state, self.remote, self.bin_dir): d.mkdir()
        (self.bin_dir / "rclone").write_text(FAKE_RCLONE, encoding="utf-8"); (self.bin_dir / "rclone").chmod(0o755)
        self.cfg = self.tmp / "backup.json"; self.cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:vps-store-backup-enc", "recipient": str(self.recipient)}), encoding="utf-8")

    def run_copy(self, extra=None, args=(), cwd=None, state=None, academy_db=None):
        env = {**os.environ, "PATH": f"{self.bin_dir}:{os.environ['PATH']}", "FAKE_REMOTE_ROOT": str(self.remote), "AP_BACKUP_CONFIG": str(self.cfg), **(extra or {})}
        adb = str(self.tmp / "absent-academy.sqlite") if academy_db is None else str(academy_db)
        st = str(self.state) if state is None else str(state)
        return subprocess.run(["python3", "-I", "-B", str(SCRIPT), "--work", str(self.work), "--repos", str(self.repos), "--state", st, "--academy-db", adb, *args], capture_output=True, text=True, env=env, cwd=cwd)

    def restore(self, enc: Path) -> Path:
        self.assertFalse(enc.read_bytes().startswith(b"\x1f\x8b"))
        plain, out = self.tmp / "restored.tar.gz", self.tmp / "extracted"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        m = re.fullmatch(r"live-copy-[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.tar\.gz\.gpg", enc.name)
        self.assertIsNotNone(m); self.assertTrue(sha256(plain).startswith(m.group(1)))
        with tarfile.open(plain, "r:gz") as tf: tf.extractall(out, filter="data")
        return out

    def make_repo(self, name: str, unpushed: bool, detached_wt: bool = False, parent: Path | None = None) -> tuple[Path, str, str]:
        base = self.repos if parent is None else parent
        base.mkdir(parents=True, exist_ok=True)
        bare, repo = self.tmp / f"origin-{name}.git", base / name; bare.mkdir()
        git(bare, "init", "--bare", "-b", "main"); git(base, "clone", str(bare), name)
        (repo / "a.txt").write_text("base\n", encoding="utf-8"); git(repo, "add", "a.txt"); git(repo, "commit", "-m", "base"); git(repo, "push", "-u", "origin", "main")
        det_sha = ""
        if unpushed:
            git(repo, "checkout", "-b", "feat"); (repo / "b.txt").write_text("local\n", encoding="utf-8"); git(repo, "add", "b.txt"); git(repo, "commit", "-m", "unpushed")
        if detached_wt:
            wt = self.tmp / f"wt-{name}"; git(repo, "worktree", "add", "--detach", str(wt))
            (wt / "d.txt").write_text("detached\n", encoding="utf-8"); git(wt, "add", "d.txt"); git(wt, "commit", "-m", "detached"); det_sha = git(wt, "rev-parse", "HEAD")
        return bare, git(repo, "rev-parse", "HEAD"), det_sha

    def write_work(self, rel: str, body: str = "x\n") -> Path:
        p = self.work / rel; p.parent.mkdir(parents=True, exist_ok=True); p.write_text(body, encoding="utf-8"); return p

    def test_synthetic_tree_and_unpushed_bundle_restore_with_equal_hashes(self) -> None:
        want = {r: sha256(self.write_work(r, b)) for r, b in {"ws-task-a/notes.md": "hello\n", "ws-task-a/sub/data.json": '{"ok":1}\n', "ap-task-b/secret-scan-notes.md": "doc\n", "ont-task-c/dedup.py": "pass\n"}.items()}
        bare, unpushed_sha, det_sha = self.make_repo("lifecycle-platform", True, detached_wt=True)
        self.make_repo("kcpalantir-dashboard", False)
        corpus_bare, corpus_sha, _ = self.make_repo("reference-docs", True, parent=self.tmp / "external")
        res = self.run_copy(args=("--extra-repo", f"lifecycle-corpus={self.tmp / 'external' / 'reference-docs'}"), cwd=self.tmp, state="state")
        self.assertEqual(res.returncode, 0, res.stderr)
        folder = self.remote / "gdrive-lifecycle" / "vps-live-copy-enc"; self.assertFalse((self.remote / "gdrive-lifecycle" / "vps-store-backup-enc").exists())
        out = self.restore(next(folder.iterdir()))
        self.assertEqual({str(p.relative_to(out / "work")): sha256(p) for p in (out / "work").rglob("*") if p.is_file()}, want)
        bundle = out / "bundles" / "lifecycle-platform.bundle"; self.assertTrue(bundle.is_file()); self.assertFalse((out / "bundles" / "kcpalantir-dashboard.bundle").exists())
        clone = self.tmp / "restore-clone"; git(self.tmp, "clone", str(bare), str(clone))
        git(clone, "bundle", "verify", str(bundle)); git(clone, "fetch", str(bundle), "refs/heads/feat:refs/heads/feat"); self.assertEqual(git(clone, "rev-parse", "refs/heads/feat"), unpushed_sha)
        git(clone, "fetch", str(bundle), "worktrees/wt-lifecycle-platform/HEAD:refs/heads/detached"); self.assertEqual(git(clone, "rev-parse", "refs/heads/detached"), det_sha)
        cbundle = out / "bundles" / "lifecycle-corpus.bundle"; self.assertTrue(cbundle.is_file())
        cclone = self.tmp / "restore-corpus"; git(self.tmp, "clone", str(corpus_bare), str(cclone))
        git(cclone, "bundle", "verify", str(cbundle)); git(cclone, "fetch", str(cbundle), "refs/heads/feat:refs/heads/feat"); self.assertEqual(git(cclone, "rev-parse", "refs/heads/feat"), corpus_sha)
        bad = self.run_copy(args=("--extra-repo", f"academy-platform={self.tmp / 'external' / 'reference-docs'}"))
        self.assertEqual(bad.returncode, 2); self.assertIn("config_invalid", bad.stderr)

    def test_each_exclusion(self) -> None:
        outside = self.tmp / "outside.txt"; outside.write_text("no\n", encoding="utf-8"); self.write_work("ws-task-a/keep.txt", "keep\n")
        cases = {
            "wt": ("ws-task-a/wt/a.rs",),
            "target": ("ws-task-a/target/b",),
            "node_modules": ("ws-task-a/node_modules/c.js",),
            "edu": ("edu-lessons/s.md", "edu-bak.tgz", "ws-edu-decision-evidence/exam.pdf", "ws-edu-host-ontology/plan.md"),
            "academy": ("academy-mcp-v2-backlog/scratch/roster-textbooks-20261207.jsonl", "academy-mcp-v2-backlog/scratch/prior-teacher-dailytest-20261207.jsonl", "academy-mcp-v2-backlog/scratch/sample-student-textbooks-20261207.md", "acad-reliability-review/note.md", "ws-task-a/store/academy_memory.sqlite", "ws-task-a/sub/student-notes.md", "ws-task-a/sub/roster-export.jsonl"),
            "dumps": ("ws-task-a/checkpoint-20261218-full/request_unrouted_meta.jsonl", "ws-task-a/checkpoint-20261218/unit.jsonl", "ws-task-a/data/20261212T0204Z/store_unit.jsonl", "ws-task-a/evidence/e2e3/program-status.txt", "ws-task-a/batch/run-1/requests.jsonl", "ws-task-a/proof/store/work.sqlite"),
            "archives": ("ws-task-a/scratch/rescued.bundle", "ws-task-a/scratch/snap.sqlite", "ws-task-a/scratch/schema.dump", "ws-task-a/scratch/nested.tar.gz", "ws-task-a/scratch/blob.zip"),
            "unlisted_work": ("unlisted-project/notes.md", "problem-edit/src/a.ts", "top-level.txt"),
            "phone": ("phone-ops/p.txt", "ws-task-a/phone/decisions.md"),
            "private": ("private/d.txt", "ws-task-a/private/n.txt", "ws-task-a/private-students/x.json"),
            "env": ("ws-task-a/.env", "ws-task-a/.env.local", "ws-task-a/app.env"),
            "credential": ("ws-task-a/credentials.json", "ws-task-a/service-account.json", "ws-task-a/client_secret_1.json", "ws-task-a/api.key", "ws-task-a/cert.pem", "ws-task-a/bot.token", "ws-task-a/rclone.conf", "ws-task-a/id_ed25519", "ws-task-a/.netrc"),
        }
        for rel in (r for ps in cases.values() for r in ps): self.write_work(rel)
        (self.work / "ws-task-a" / "link.txt").symlink_to(outside)
        for blocked_repo in ("academy-platform", "education-dc-gang-a", "phone-harness-workspace", "edu-private", "unlisted-repo"):
            self.make_repo(blocked_repo, True)
        (self.repos / "education-platform").symlink_to(self.repos / "academy-platform")
        self.assertEqual(self.run_copy().returncode, 0)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        for kind, paths in cases.items():
            with self.subTest(exclusion=kind): self.assertTrue(all(r not in restored for r in paths))
        with self.subTest(exclusion="repos"): self.assertFalse((out / "bundles").exists())
        self.assertEqual(restored, {"ws-task-a/keep.txt"})

    def test_skips_student_content_from_academy_db_and_scratch_and_reports_count_only(self) -> None:
        db = self.tmp / "academy_memory.sqlite"
        con = sqlite3.connect(db)
        con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
        con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
        con.execute("INSERT INTO heads VALUES (?, ?, ?)", ("student", "synth-alpha-01", json.dumps({"name": {"kind": "text", "value": "가상학생갑"}, "slug": {"kind": "text", "value": "synth-alpha-01"}, "student_id": {"kind": "text", "value": "9001234"}})))
        con.execute("INSERT INTO history VALUES (?, ?, ?)", ("student", "synth-beta-02", json.dumps({"name": {"kind": "text", "value": "가상학생을"}, "slug": {"kind": "text", "value": "synth-beta-02"}})))
        con.commit(); con.close()
        self.write_work("academy-backlog/scratch/roster.jsonl", json.dumps({"studentName": "가상학생병"}) + "\n")
        self.write_work("ws-task-a/clean.md", "pure engineering notes\n")
        self.write_work("ws-task-a/note-by-name.txt", "DailyRecord draft for 가상학생갑 score 90\n")
        self.write_work("ws-task-a/note-by-slug.md", "follow-up on SYNTH_ALPHA_01 memo\n")
        self.write_work("ws-task-a/note-by-history.md", "legacy note for 가상학생을\n")
        self.write_work("ws-task-a/note-by-scratch.md", "homework note for 가상학생병\n")
        self.write_work("ws-task-a/note-by-id.txt", "record id 9001234 pending\n")
        self.write_work("ws-task-a/note-by-escaped.json", json.dumps({"note": "draft for 가상학생갑"}) + "\n")
        self.write_work("ws-task-a/가상학생갑-memo.md", "plain body\n")
        self.write_work("ws-task-a/note-by-boundary.txt", ("a" * 65532) + "가상학생갑\n")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("skipped=8", res.stdout)
        for leak in ("가상학생갑", "가상학생을", "가상학생병", "synth-alpha-01", "synth-beta-02", "9001234", "note-by-name"):
            self.assertNotIn(leak, res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, {"ws-task-a/clean.md"})
        bad_db = self.tmp / "corrupt.sqlite"; bad_db.write_bytes(b"not-a-sqlite-db")
        fail_res = self.run_copy(academy_db=bad_db)
        self.assertEqual(fail_res.returncode, 3); self.assertIn("student_terms_failed", fail_res.stderr)
        link_db = self.tmp / "link.sqlite"; link_db.symlink_to(db)
        link_res = self.run_copy(academy_db=link_db)
        self.assertEqual(link_res.returncode, 3); self.assertIn("student_terms_failed", link_res.stderr)

    def test_vanished_and_shrunk_live_files_do_not_abort(self) -> None:
        keep = self.write_work("ws-task-a/keep.txt", "steady\n")
        shrunk = self.write_work("ws-task-a/shrunk.txt", "short\n")
        mod = load_script()
        tar_path = self.tmp / "live.tar.gz"
        real_walk, real_fstat = os.walk, os.fstat
        def walk_with_vanished(top, *a, **kw):
            for root, dirs, files in real_walk(top, *a, **kw):
                yield root, dirs, [*files, "vanished.txt"]
        def inflated_fstat(fd):
            st = real_fstat(fd)
            return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, st.st_uid, st.st_gid, st.st_size + 512, st.st_atime, st.st_mtime, st.st_ctime))
        with mock.patch("os.walk", side_effect=walk_with_vanished), mock.patch("os.fstat", side_effect=inflated_fstat):
            mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        out = self.tmp / "live-out"
        with tarfile.open(tar_path, "r:gz") as tf: tf.extractall(out, filter="data")
        self.assertEqual(sha256(out / "work" / "ws-task-a" / "keep.txt"), sha256(keep))
        self.assertEqual(sha256(out / "work" / "ws-task-a" / "shrunk.txt"), sha256(shrunk))
        self.assertFalse((out / "work" / "ws-task-a" / "vanished.txt").exists())

    def test_keeps_seven_failed_upload_and_units(self) -> None:
        folder = self.remote / "gdrive-lifecycle" / "vps-live-copy-enc"; folder.mkdir(parents=True)
        seeded = [f"live-copy-2026010{d}T035000Z-{'a' * 12}.tar.gz.gpg" for d in range(1, 9)]
        for n in (*seeded, "keep-me.txt"): (folder / n).write_bytes(b"old")
        self.write_work("ws-task-a/a.txt")
        for env, code in (({"FAKE_RCLONE_FAIL": "copyto"}, "remote_copy_failed"), ({"FAKE_RCLONE_FAIL": "lsf"}, "remote_list_failed"), ({"FAKE_RCLONE_BAD_MD5": "1"}, "remote_verify_failed"), ({"FAKE_RCLONE_FAIL": "deletefile"}, "remote_prune_failed")):
            res = self.run_copy(env); self.assertEqual(res.returncode, 3, res.stderr); self.assertIn(code, res.stderr)
            if code != "remote_prune_failed": self.assertTrue(all((folder / n).exists() for n in seeded))
        self.assertEqual(self.run_copy({"AP_BACKUP_CONFIG": str(self.tmp / "missing.json")}).returncode, 2); self.assertEqual(self.run_copy().returncode, 0)
        names = sorted(p.name for p in folder.iterdir()); copies = [n for n in names if n.startswith("live-copy-")]
        self.assertEqual(len(copies), 7); self.assertIn("keep-me.txt", names); self.assertNotIn(seeded[0], copies); self.assertNotIn(seeded[1], copies)
        svc, tmr = (DEPLOY / "ap-live-copy.service").read_text(encoding="utf-8").splitlines(), (DEPLOY / "ap-live-copy.timer").read_text(encoding="utf-8").splitlines()
        self.assertIn("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-live-copy --extra-repo lifecycle-corpus=/root/workspace/external/reference-docs", svc)
        self.assertFalse(any(l.startswith("Environment=ONT_ROLE=") for l in svc)); self.assertIn("ProtectSystem=full", svc); self.assertTrue(any(l.startswith("OnCalendar=*-*-* ") for l in tmr))

    def test_dedup_hardlinks_empty_snapshot_and_gzip_level_6(self) -> None:
        body = "same-payload-bytes\n" * 40
        a_same = self.write_work("ws-dir-a/same.txt", body)
        b_same = self.write_work("ws-dir-b/same.txt", body)
        os.chmod(a_same, 0o644); os.utime(a_same, (1700000100, 1700000100))
        os.chmod(b_same, 0o600); os.utime(b_same, (1700000200, 1700000200))
        b_diff = self.write_work("ws-dir-b/diff.txt", body[:-1] + "X")
        self.write_work("ws-dir-a/empty.txt", "")
        self.write_work("ws-dir-b/empty.txt", "")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        m = re.fullmatch(r"live-copy: ok \S+ files=(\d+) links=(\d+) patches=(\d+) skipped=(\d+) cpu=([0-9.]+)s\n?", res.stdout)
        self.assertIsNotNone(m, f"unexpected summary line: {res.stdout!r}")
        self.assertEqual(tuple(int(x) for x in m.groups()[:4]), (4, 1, 0, 0))
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        plain = self.tmp / "dedup.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        with tarfile.open(plain, "r:gz") as tf:
            members = {ti.name: ti for ti in tf.getmembers()}
        self.assertEqual(members["work/ws-dir-a/same.txt"].type, tarfile.REGTYPE)
        self.assertEqual(members["work/ws-dir-a/same.txt"].size, len(body.encode("utf-8")))
        lnk = members["work/ws-dir-b/same.txt"]
        self.assertEqual(lnk.type, tarfile.LNKTYPE)
        self.assertEqual(lnk.linkname, "work/ws-dir-a/same.txt")
        self.assertEqual(lnk.size, 0)
        self.assertEqual(lnk.mode, 0o600)
        self.assertEqual(lnk.mtime, 1700000200)
        self.assertEqual(members["work/ws-dir-b/diff.txt"].type, tarfile.REGTYPE)
        for emp in ("work/ws-dir-a/empty.txt", "work/ws-dir-b/empty.txt"):
            self.assertEqual(members[emp].type, tarfile.REGTYPE)
            self.assertEqual(members[emp].size, 0)
        out = self.tmp / "dedup-out"; out.mkdir(mode=0o700)
        with tarfile.open(plain, "r:gz") as tf: tf.extractall(out, filter="data")
        self.assertEqual(sha256(out / "work/ws-dir-a/same.txt"), sha256(a_same))
        self.assertEqual(sha256(out / "work/ws-dir-b/same.txt"), sha256(b_same))
        self.assertEqual(sha256(out / "work/ws-dir-b/diff.txt"), sha256(b_diff))
        self.assertEqual((out / "work/ws-dir-a/same.txt").stat().st_ino, (out / "work/ws-dir-b/same.txt").stat().st_ino)
        copied = self.tmp / "dedup-copied"
        subprocess.run(["cp", "-r", "--no-preserve=links", str(out / "work"), str(copied)], check=True)
        sa, sb = (copied / "ws-dir-a/same.txt").stat(), (copied / "ws-dir-b/same.txt").stat()
        self.assertNotEqual(sa.st_ino, sb.st_ino)
        self.assertEqual((sa.st_nlink, sb.st_nlink), (1, 1))
        self.assertEqual(sha256(copied / "ws-dir-a/same.txt"), sha256(a_same))
        self.assertEqual(sha256(copied / "ws-dir-b/same.txt"), sha256(b_same))
        # Verify gzip compresslevel=6 and snapshot-based dedup under mid-read change.
        mod = load_script()
        tar_path = self.tmp / "lvl6.tar.gz"
        seen_levels: list[object] = []
        real_open = tarfile.open
        def spy_open(*a, **kw):
            seen_levels.append(kw.get("compresslevel"))
            return real_open(*a, **kw)
        real_fdopen = os.fdopen
        class MutatedReader:
            def __init__(self, data: bytes): self._data = data; self._pos = 0
            def __enter__(self): return self
            def __exit__(self, *a): pass
            def read(self, n: int = -1) -> bytes:
                out_b = self._data[self._pos:self._pos + n]; self._pos += len(out_b); return out_b
        call_n = 0
        def mutating_fdopen(fd, mode="r", *a, **kw):
            nonlocal call_n
            if os.path.samefile(fd, b_same) and call_n == 0:
                call_n += 1; os.close(fd); return MutatedReader(b"changed-during-read\n")
            return real_fdopen(fd, mode, *a, **kw)
        with mock.patch("tarfile.open", side_effect=spy_open), mock.patch("os.fdopen", side_effect=mutating_fdopen):
            mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertEqual(seen_levels, [6])
        with tarfile.open(tar_path, "r:gz") as tf:
            ti = tf.getmember("work/ws-dir-b/same.txt")
            self.assertEqual(ti.type, tarfile.REGTYPE)
            self.assertEqual(tf.extractfile(ti).read(), b"changed-during-read\n")

    def test_term_dedup_twin_and_path_hit(self) -> None:
        db = self.tmp / "academy_memory.sqlite"
        con = sqlite3.connect(db)
        con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
        con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
        con.execute("INSERT INTO heads VALUES (?, ?, ?)", ("student", "synth-alpha-01", json.dumps({"name": "가상학생갑"})))
        con.commit(); con.close()
        self.write_work("ws-task-a/00-가상학생갑-path-only.txt", "shared-clean-0\n")
        self.write_work("ws-task-a/01-clean-shared.txt", "shared-clean-0\n")
        self.write_work("ws-task-a/02-twin-first.txt", "note for 가상학생갑\n")
        self.write_work("ws-task-a/03-twin-second.txt", "note for 가상학생갑\n")
        self.write_work("ws-task-a/04-clean-target.txt", "shared-clean-1\n")
        self.write_work("ws-task-a/가상학생갑-path-of-stored.txt", "shared-clean-1\n")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        m = re.fullmatch(r"live-copy: ok \S+ files=(\d+) links=(\d+) patches=(\d+) skipped=(\d+) cpu=([0-9.]+)s\n?", res.stdout)
        self.assertIsNotNone(m, f"unexpected summary line: {res.stdout!r}")
        self.assertEqual(tuple(int(x) for x in m.groups()[:4]), (2, 0, 0, 4))
        for leak in ("가상학생갑", "synth-alpha-01", "twin-first", "twin-second", "path-only", "path-of-stored"):
            self.assertNotIn(leak, res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, {"ws-task-a/01-clean-shared.txt", "ws-task-a/04-clean-target.txt"})

    def test_lifecycle_and_studio_prefixes_keep_inner_exclusions(self) -> None:
        keep = ("lifecycle-platform-notes/plan.md", "studio-music-art/design.md")
        drop = (
            "edu-lessons/a.md",
            "acad-notes/b.md",
            "academy-ops/c.md",
            "phone-ops/d.md",
            "lifecycle-platform-notes/edu-sub/e.md",
            "lifecycle-platform-notes/acad-sub/f.md",
            "lifecycle-platform-notes/academy-sub/g.md",
            "lifecycle-platform-notes/phone-sub/h.md",
            "lifecycle-platform-notes/lessons/i.md",
            "lifecycle-edu-bad/j.md",
            "studio-music-art/wt/k.rs",
            "studio-music-art/api.key",
        )
        for rel in (*keep, *drop): self.write_work(rel, f"body:{rel}\n")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, set(keep))

    def test_worktree_patches_untracked_limits_index_and_collisions(self) -> None:
        db = self.tmp / "academy_memory.sqlite"
        con = sqlite3.connect(db)
        con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
        con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
        con.execute("INSERT INTO heads VALUES (?, ?, ?)", ("student", "synth-beta-02", json.dumps({"name": "가상학생갑"})))
        con.commit(); con.close()
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / ".gitignore").write_text("*.ignored\n", encoding="utf-8")
        (repo / "del.txt").write_text("remove me\n", encoding="utf-8")
        (repo / "bin.dat").write_bytes(b"\x00\x01\x02\xff\xfe")
        (repo / "big.txt").write_text("line\n", encoding="utf-8")
        git(repo, "add", ".gitignore", "del.txt", "bin.dat", "big.txt")
        git(repo, "commit", "-m", "fixture base"); git(repo, "push", "origin", "main")
        head_sha = git(repo, "rev-parse", "HEAD")

        wt_dirty = self.tmp / "wt-dirty"
        git(repo, "worktree", "add", "-b", "dirty", str(wt_dirty), head_sha)
        (wt_dirty / "a.txt").write_text("changed\n", encoding="utf-8")
        (wt_dirty / "del.txt").unlink()
        (wt_dirty / "bin.dat").write_bytes(b"\x00\xff\x80\x7f\x01")
        (wt_dirty / "sub").mkdir(); (wt_dirty / "sub/new.txt").write_text("untracked clean\n", encoding="utf-8")
        (wt_dirty / "skip.ignored").write_text("ignored\n", encoding="utf-8")
        (wt_dirty / "wt").mkdir(); (wt_dirty / "wt/bad.txt").write_text("excluded dir\n", encoding="utf-8")
        (wt_dirty / "api.key").write_text("fake\n", encoding="utf-8")
        (wt_dirty / "huge.bin").write_bytes(b"h" * 5_100_000)
        (wt_dirty / "term.txt").write_text("memo 가상학생갑\n", encoding="utf-8")
        outside = self.tmp / "outside-wt.txt"; outside.write_text("no\n", encoding="utf-8")
        (wt_dirty / "ext-link").symlink_to(outside)

        wt_same_1 = self.tmp / "p1" / "same-name"
        wt_same_2 = self.tmp / "p2" / "same-name"
        wt_same_1.parent.mkdir(); wt_same_2.parent.mkdir()
        git(repo, "worktree", "add", "-b", "s1", str(wt_same_1), head_sha)
        git(repo, "worktree", "add", "-b", "s2", str(wt_same_2), head_sha)
        (wt_same_1 / "a.txt").write_text("one\n", encoding="utf-8")
        (wt_same_2 / "a.txt").write_text("two\n", encoding="utf-8")

        wt_term = self.tmp / "wt-term-patch"
        git(repo, "worktree", "add", "-b", "tp", str(wt_term), head_sha)
        (wt_term / "a.txt").write_text("patch for 가상학생갑\n", encoding="utf-8")

        wt_big = self.tmp / "wt-big-patch"
        git(repo, "worktree", "add", "-b", "bp", str(wt_big), head_sha)
        (wt_big / "big.txt").write_text("x" * 100 + "\n" + ("y" * 99 + "\n") * 210_000, encoding="utf-8")

        main_idx = Path(git(repo, "rev-parse", "--git-path", "index"))
        dirty_idx = Path(git(wt_dirty, "rev-parse", "--git-path", "index"))
        if not main_idx.is_absolute(): main_idx = repo / main_idx
        if not dirty_idx.is_absolute(): dirty_idx = wt_dirty / dirty_idx
        before_main = (main_idx.read_bytes(), main_idx.stat().st_mtime_ns)
        before_dirty = (dirty_idx.read_bytes(), dirty_idx.stat().st_mtime_ns)

        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual((main_idx.read_bytes(), main_idx.stat().st_mtime_ns), before_main)
        self.assertEqual((dirty_idx.read_bytes(), dirty_idx.stat().st_mtime_ns), before_dirty)
        m = re.fullmatch(r"live-copy: ok \S+ files=(\d+) links=(\d+) patches=(\d+) skipped=(\d+) cpu=([0-9.]+)s\n?", res.stdout)
        self.assertIsNotNone(m, f"unexpected summary line: {res.stdout!r}")
        self.assertEqual(tuple(int(x) for x in m.groups()[:4]), (1, 0, 3, 4))
        for leak in ("가상학생갑", "synth-beta-02", "wt-term-patch", "term.txt"):
            self.assertNotIn(leak, res.stdout + res.stderr)

        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        pdir = out / "patches" / "lifecycle-platform"
        all_patches = sorted(p.name for p in pdir.glob("*.patch"))
        self.assertEqual(len(all_patches), 3, all_patches)
        self.assertIn("wt-dirty.patch", all_patches)
        self.assertNotIn("wt-term-patch.patch", all_patches)
        self.assertNotIn("wt-big-patch.patch", all_patches)
        same_patches = [p for p in all_patches if p != "wt-dirty.patch"]
        self.assertEqual(len(same_patches), 2)
        self.assertNotEqual(same_patches[0], same_patches[1])

        untracked_files = {str(p.relative_to(pdir / "wt-dirty" / "untracked")) for p in (pdir / "wt-dirty" / "untracked").rglob("*") if p.is_file()}
        self.assertEqual(untracked_files, {"sub/new.txt"})

        clean = self.tmp / "clean-dirty"
        git(self.tmp, "clone", str(bare), str(clean))
        git(clean, "checkout", "--detach", head_sha)
        git(clean, "apply", "--binary", str(pdir / "wt-dirty.patch"))
        shutil.copytree(pdir / "wt-dirty" / "untracked", clean, dirs_exist_ok=True)
        self.assertEqual((clean / "a.txt").read_text(encoding="utf-8"), "changed\n")
        self.assertFalse((clean / "del.txt").exists())
        self.assertEqual((clean / "bin.dat").read_bytes(), b"\x00\xff\x80\x7f\x01")
        self.assertEqual((clean / "sub/new.txt").read_text(encoding="utf-8"), "untracked clean\n")

        seen_texts = set()
        for i, sp in enumerate(same_patches):
            c = self.tmp / f"clean-same-{i}"
            git(self.tmp, "clone", str(bare), str(c))
            git(c, "checkout", "--detach", head_sha)
            git(c, "apply", "--binary", str(pdir / sp))
            seen_texts.add((c / "a.txt").read_text(encoding="utf-8"))
        self.assertEqual(seen_texts, {"one\n", "two\n"})

    def test_vanished_worktree_and_merge_in_progress(self) -> None:
        self.make_repo("lifecycle-platform", False)
        wt_gone = self.tmp / "wt-gone"
        git(self.repos / "lifecycle-platform", "worktree", "add", "-b", "gone", str(wt_gone))
        shutil.rmtree(wt_gone)

        self.make_repo("kcpalantir-dashboard", False)
        dash = self.repos / "kcpalantir-dashboard"
        git(dash, "checkout", "-b", "side")
        (dash / "a.txt").write_text("side\n", encoding="utf-8")
        git(dash, "add", "a.txt"); git(dash, "commit", "-m", "side")
        git(dash, "checkout", "main")
        (dash / "a.txt").write_text("main\n", encoding="utf-8")
        git(dash, "add", "a.txt"); git(dash, "commit", "-m", "main")
        mr = subprocess.run(["git", "-C", str(dash), "merge", "side"], capture_output=True, text=True, env={**os.environ, **GIT_ENV})
        self.assertNotEqual(mr.returncode, 0)
        self.assertTrue((dash / ".git" / "MERGE_HEAD").exists())

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        m = re.fullmatch(r"live-copy: ok \S+ files=(\d+) links=(\d+) patches=(\d+) skipped=(\d+) cpu=([0-9.]+)s\n?", res.stdout)
        self.assertIsNotNone(m, f"unexpected summary line: {res.stdout!r}")
        self.assertEqual(int(m.group(3)), 1)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        patch = out / "patches" / "kcpalantir-dashboard" / "kcpalantir-dashboard.patch"
        self.assertTrue(patch.is_file())
        self.assertGreater(patch.stat().st_size, 0)

    def test_crash_replay_from_restore_txt(self) -> None:
        shared = "shared-synth-payload\n" * 20
        self.write_work("ws-alpha/shared.txt", shared)
        orig_dir = self.work / "ws-beta"
        self.write_work("ws-beta/shared.txt", shared)
        self.write_work("ws-beta/sub/plan.txt", "beta-plan\n")
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        wt = self.tmp / "wt-invented"
        git(repo, "worktree", "add", "-b", "synth-topic", str(wt))
        (wt / "committed.txt").write_text("unpushed-commit-body\n", encoding="utf-8")
        git(wt, "add", "committed.txt")
        git(wt, "commit", "-m", "unpushed synth")
        wt_head = git(wt, "rev-parse", "HEAD")
        (wt / "a.txt").write_text("edited-in-wt\n", encoding="utf-8")
        (wt / "extra").mkdir()
        (wt / "extra" / "note.txt").write_text("untracked-in-wt\n", encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        crash = self.tmp / "crash"
        crash.mkdir(mode=0o700)
        plain = crash / "archive.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        m = re.fullmatch(r"live-copy-[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.tar\.gz\.gpg", enc.name)
        self.assertIsNotNone(m)
        self.assertTrue(sha256(plain).startswith(m.group(1)))

        with tarfile.open(plain, "r:gz") as tf:
            members = tf.getmembers()
            self.assertGreater(len(members), 0)
            first = members[0]
            self.assertEqual(first.name, "RESTORE.txt")
            self.assertEqual(first.type, tarfile.REGTYPE)
            self.assertEqual(first.mode, 0o600)
            for ti in members:
                self.assertEqual((ti.uid, ti.gid, ti.uname, ti.gname), (0, 0, "", ""), ti.name)
            restore_txt = tf.extractfile(first).read().decode("utf-8")

        self.assertLessEqual(len(restore_txt.splitlines()), 42)
        for forbidden in ("gdrive", "rclone", "park-kyungchan", "vps-live-copy-enc", "vps-store-backup-enc"):
            self.assertNotIn(forbidden, restore_txt.lower())
        cmds = [ln.strip() for ln in restore_txt.splitlines() if re.match(r"^\s+(tar|cp|git)\s+", ln)]
        self.assertEqual([c.split()[0] for c in cmds], ["tar", "cp", "git", "git", "git", "git", "git", "cp"])

        extract = crash / "extract"
        extract.mkdir(mode=0o700)
        dest = crash / "restored-ws-beta"
        clone = crash / "restored-wt"
        patch = extract / "patches" / "lifecycle-platform" / "wt-invented.patch"
        bundle = extract / "bundles" / "lifecycle-platform.bundle"
        untracked = extract / "patches" / "lifecycle-platform" / "wt-invented" / "untracked"

        def run_cmd(raw: str, mapping: dict[str, str]) -> None:
            cmd = raw
            for k, v in mapping.items():
                cmd = cmd.replace(k, v)
            subprocess.run(cmd, shell=True, check=True, cwd=crash, capture_output=True, text=True)

        base_map = {
            "<archive>": str(plain),
            "<extract>": str(extract),
            "<dir>": "ws-beta",
            "<dest>": str(dest),
            "<repo-url>": str(bare),
            "<clone>": str(clone),
            "<bundle>": str(bundle),
            "<patch>": str(patch),
            "<untracked>": str(untracked),
        }
        run_cmd(cmds[0], base_map)
        run_cmd(cmds[1], base_map)
        hdr = {}
        for ln in patch.read_text(encoding="utf-8").splitlines():
            if not ln.strip():
                break
            k, v = ln.split(":", 1)
            hdr[k.strip()] = v.strip()
        self.assertEqual(hdr["Repository"], "lifecycle-platform")
        self.assertEqual(hdr["Branch"], "synth-topic")
        self.assertEqual(hdr["HEAD"], wt_head)
        base_map["<commit>"] = hdr["HEAD"]
        for raw in cmds[2:]:
            run_cmd(raw, base_map)

        def tree_bytes(root: Path) -> dict[str, bytes]:
            return {
                str(p.relative_to(root)): p.read_bytes()
                for p in sorted(root.rglob("*"))
                if p.is_file() and ".git" not in p.relative_to(root).parts
            }

        self.assertEqual(tree_bytes(dest), tree_bytes(orig_dir))
        self.assertEqual((dest / "shared.txt").stat().st_nlink, 1)
        self.assertEqual(tree_bytes(clone), tree_bytes(wt))

    def test_untracked_only_detached_header_and_readme_split(self) -> None:
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        wt_u = self.tmp / "wt-untracked-only"
        git(repo, "worktree", "add", "--detach", str(wt_u))
        det_head = git(wt_u, "rev-parse", "HEAD")
        (wt_u / "only-new.txt").write_text("fresh\n", encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        patch = out / "patches" / "lifecycle-platform" / "wt-untracked-only.patch"
        self.assertTrue(patch.is_file())
        txt = patch.read_text(encoding="utf-8")
        self.assertNotIn("diff --git", txt)
        self.assertIn("Repository: lifecycle-platform", txt)
        self.assertIn("Branch: detached", txt)
        self.assertIn(f"HEAD: {det_head}", txt)
        self.assertEqual((out / "patches" / "lifecycle-platform" / "wt-untracked-only" / "untracked" / "only-new.txt").read_text(encoding="utf-8"), "fresh\n")

        readme = (DEPLOY / "README.md").read_text(encoding="utf-8")
        sec = readme.split("## Restore from the live copy", 1)[1].split("\n## ", 1)[0]
        self.assertIn("RESTORE.txt", sec)
        self.assertIn("1.8 GB", sec)
        self.assertIn("vps-live-copy-enc", sec)
        self.assertIn("12 hex", sec)
        self.assertIn("/dev/shm/live-copy-key.", sec)
        self.assertNotIn("mktemp -d /dev/shm/live-copy-restore.", sec)
        self.assertNotIn("cp -r --no-preserve=links", sec)
        self.assertNotIn("git bundle verify", sec)
        self.assertNotIn("git apply --binary", sec)

if __name__ == "__main__": unittest.main()
