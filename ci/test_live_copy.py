"""Tests of scripts/ap-live-copy and deploy/ap-live-copy.{service,timer}."""
import errno, hashlib, importlib.machinery, importlib.util, json, os, re, shutil, socket, sqlite3, stat, subprocess, tarfile, tempfile, unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT, DEPLOY = REPO / "scripts" / "ap-live-copy", REPO / "deploy"
SUMMARY_RE = re.compile(r"live-copy: (ok|partial) \S+ files=(\d+) links=(\d+) worktrees=(\d+) skipped=(\d+) named=(\d+) unread=(\d+) cpu=([0-9.]+)s\n?")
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
    if os.environ.get("FAKE_RCLONE_NONUTF8"):
        sys.stdout.buffer.write(b"0"*32 + b";1;bad-\\xff-name.txt\\n")
elif cmd == "deletefile": os.remove(path(sys.argv[2]))
else: sys.exit(2)
"""
GIT_ENV = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@e.invalid", "GIT_COMMITTER_NAME": "t", "GIT_COMMITTER_EMAIL": "t@e.invalid"}
sha256 = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()
git = lambda cwd, *a: subprocess.run(["git", "-C", str(cwd), *a], check=True, capture_output=True, text=True, env={**os.environ, **GIT_ENV}).stdout.strip()
git_b = lambda cwd, *a: subprocess.run(["git", "-C", str(cwd), *a], check=True, capture_output=True, env={**os.environ, **GIT_ENV}).stdout

def load_script():
    loader = importlib.machinery.SourceFileLoader("ap_live_copy", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod

def parse_summary(out: str, state: str = "ok") -> tuple[int, int, int, int, int, int]:
    m = SUMMARY_RE.fullmatch(out)
    assert m is not None, f"unexpected summary line: {out!r}"
    assert m.group(1) == state, f"expected {state}, got: {out!r}"
    return tuple(int(x) for x in m.groups()[1:7])

def make_student_db(path: Path, name: str = "가상학생갑", slug: str = "synth-alpha-01", sid: str = "9001234") -> Path:
    con = sqlite3.connect(path)
    con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
    con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
    con.execute("INSERT INTO heads VALUES (?, ?, ?)", ("student", slug, json.dumps({"name": {"kind": "text", "value": name}, "slug": {"kind": "text", "value": slug}, "student_id": {"kind": "text", "value": sid}})))
    con.commit(); con.close()
    return path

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
        if out.exists(): shutil.rmtree(out)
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
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        counts = parse_summary(res.stdout)
        self.assertGreater(counts[4], 0)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        for kind, paths in cases.items():
            with self.subTest(exclusion=kind): self.assertTrue(all(r not in restored for r in paths))
        with self.subTest(exclusion="repos"): self.assertFalse((out / "bundles").exists())
        self.assertEqual(restored, {"ws-task-a/keep.txt"})

    def test_skips_student_content_from_academy_db_and_scratch_and_reports_count_only(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        con = sqlite3.connect(db)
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

    def test_vanished_shrunk_and_changed_live_files_do_not_abort(self) -> None:
        keep = self.write_work("ws-task-a/keep.txt", "steady\n")
        shrunk = self.write_work("ws-task-a/shrunk.txt", "short\n")
        growing = self.write_work("ws-task-a/growing.log", "line1\n")
        mod = load_script()
        tar_path = self.tmp / "live.tar.gz"
        real_walk, real_fstat = os.walk, os.fstat
        def walk_with_vanished(top, *a, **kw):
            for root, dirs, files in real_walk(top, *a, **kw):
                yield root, dirs, [*files, "vanished.txt"]
        fstat_calls = 0
        def changing_fstat(fd):
            nonlocal fstat_calls
            st = real_fstat(fd)
            if os.path.samefile(fd, growing):
                fstat_calls += 1
                if fstat_calls == 2:
                    growing.write_text("line1\nline2\n", encoding="utf-8")
                    return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, st.st_uid, st.st_gid, st.st_size + 6, st.st_atime, st.st_mtime + 1, st.st_ctime))
            return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, st.st_uid, st.st_gid, st.st_size + 512, st.st_atime, st.st_mtime, st.st_ctime))
        with mock.patch("os.walk", side_effect=walk_with_vanished), mock.patch("os.fstat", side_effect=changing_fstat):
            mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        out = self.tmp / "live-out"
        with tarfile.open(tar_path, "r:gz") as tf: tf.extractall(out, filter="data")
        self.assertEqual(sha256(out / "work" / "ws-task-a" / "keep.txt"), sha256(keep))
        self.assertEqual(sha256(out / "work" / "ws-task-a" / "shrunk.txt"), sha256(shrunk))
        self.assertEqual((out / "work" / "ws-task-a" / "growing.log").read_text(encoding="utf-8"), "line1\nline2\n")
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
        self.assertEqual(parse_summary(res.stdout), (4, 1, 0, 0, 0, 0))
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
        subprocess.run(["cp", "-rp", "--no-preserve=links", str(out / "work"), str(copied)], check=True)
        sa, sb = (copied / "ws-dir-a/same.txt").stat(), (copied / "ws-dir-b/same.txt").stat()
        self.assertNotEqual(sa.st_ino, sb.st_ino)
        self.assertEqual((sa.st_nlink, sb.st_nlink), (1, 1))
        self.assertEqual(sha256(copied / "ws-dir-a/same.txt"), sha256(a_same))
        self.assertEqual(sha256(copied / "ws-dir-b/same.txt"), sha256(b_same))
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
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        self.write_work("ws-task-a/00-가상학생갑-path-only.txt", "shared-clean-0\n")
        self.write_work("ws-task-a/01-clean-shared.txt", "shared-clean-0\n")
        self.write_work("ws-task-a/02-twin-first.txt", "note for 가상학생갑\n")
        self.write_work("ws-task-a/03-twin-second.txt", "note for 가상학생갑\n")
        self.write_work("ws-task-a/04-clean-target.txt", "shared-clean-1\n")
        self.write_work("ws-task-a/가상학생갑-path-of-stored.txt", "shared-clean-1\n")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (2, 0, 0, 4, 0, 0))
        for leak in ("가상학생갑", "synth-alpha-01", "twin-first", "twin-second", "path-only", "path-of-stored"):
            self.assertNotIn(leak, res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, {"ws-task-a/01-clean-shared.txt", "ws-task-a/04-clean-target.txt"})

    def test_lifecycle_and_studio_prefixes_keep_inner_exclusions(self) -> None:
        keep = ("lifecycle-platform-notes/plan.md", "studio-music-art/design.md")
        drop = (
            "edu-lessons/a.md", "acad-notes/b.md", "academy-ops/c.md", "phone-ops/d.md",
            "lifecycle-platform-notes/edu-sub/e.md", "lifecycle-platform-notes/acad-sub/f.md",
            "lifecycle-platform-notes/academy-sub/g.md", "lifecycle-platform-notes/phone-sub/h.md",
            "lifecycle-platform-notes/lessons/i.md", "lifecycle-edu-bad/j.md",
            "studio-music-art/wt/k.rs", "studio-music-art/api.key",
        )
        for rel in (*keep, *drop): self.write_work(rel, f"body:{rel}\n")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, set(keep))

    def test_finding1_staged_env_and_private_roster_excluded(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / ".env").write_text("SYNTH_SECRET=fake\n", encoding="utf-8")
        (repo / "private").mkdir()
        (repo / "private" / "roster.csv").write_text("id,name\n1,synth\n", encoding="utf-8")
        git(repo, "add", ".env", "private/roster.csv")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        files, links, worktrees, skipped, named, unread = parse_summary(res.stdout)
        self.assertEqual((files, links, worktrees, skipped, named, unread), (0, 0, 1, 0, 2, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
        self.assertTrue((cdir / "BASE.txt").is_file())
        self.assertFalse((cdir / "files").exists())
        for bad in (".env", "roster.csv"):
            self.assertEqual(list(out.rglob(bad)), [])

    def test_finding2_staged_korean_term_path_excluded(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        bad_rel = "메모/가상학생갑-노트.txt"
        (repo / "메모").mkdir()
        (repo / bad_rel).write_text("plain harmless text\n", encoding="utf-8")
        git(repo, "add", bad_rel)
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        files, links, worktrees, skipped, named, unread = parse_summary(res.stdout)
        self.assertEqual((files, worktrees, skipped, unread), (0, 1, 1, 0))
        self.assertNotIn("가상학생갑", res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        self.assertFalse((out / "patches").exists())
        cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
        self.assertTrue((cdir / "BASE.txt").is_file())
        self.assertFalse((cdir / "files").exists())

    def test_finding3_binary_with_nul_and_term_excluded(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / "blob.bin").write_bytes(b"\x00\x01base\x00")
        git(repo, "add", "blob.bin"); git(repo, "commit", "-m", "bin base")
        (repo / "blob.bin").write_bytes(b"\x00\x02" + "가상학생갑".encode("utf-8") + b"\x00\xff")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        files, links, worktrees, skipped, named, unread = parse_summary(res.stdout)
        self.assertEqual((files, worktrees, skipped, unread), (0, 1, 1, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        self.assertFalse((out / "patches").exists())
        cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
        self.assertTrue((cdir / "BASE.txt").is_file())
        self.assertFalse((cdir / "files" / "blob.bin").exists())

    def test_finding4_commit_and_amend_between_bundle_and_walk(self) -> None:
        for mode in ("commit", "amend"):
            with self.subTest(mode=mode):
                shutil.rmtree(self.repos); self.repos.mkdir()
                shutil.rmtree(self.remote); self.remote.mkdir()
                shutil.rmtree(self.tmp / "origin-lifecycle-platform.git", ignore_errors=True)
                bare, _, _ = self.make_repo("lifecycle-platform", False)
                repo = self.repos / "lifecycle-platform"
                (repo / "base-unpushed.txt").write_text("u\n", encoding="utf-8")
                git(repo, "add", "base-unpushed.txt"); git(repo, "commit", "-m", "unpushed base")
                c1 = git(repo, "rev-parse", "HEAD")
                mod = load_script()
                tar_path = self.tmp / f"f4-{mode}.tar.gz"
                real_run_git = mod.run_git
                fired = False
                def hook_run_git(cwd, args, *a, **kw):
                    nonlocal fired
                    res = real_run_git(cwd, args, *a, **kw)
                    if not fired and args[:2] == ["bundle", "create"]:
                        fired = True
                        (repo / "race.txt").write_text(f"{mode}-payload\n", encoding="utf-8")
                        git(repo, "add", "race.txt")
                        if mode == "commit":
                            git(repo, "commit", "-m", "race commit")
                        else:
                            git(repo, "commit", "--amend", "-m", "race amend")
                    return res
                with mock.patch.object(mod, "run_git", side_effect=hook_run_git):
                    _, files, links, worktrees, skipped, named, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
                self.assertTrue(fired)
                self.assertEqual(unread, 0)
                self.assertEqual(worktrees, 1)
                out = self.tmp / f"f4-out-{mode}"
                if out.exists(): shutil.rmtree(out)
                with tarfile.open(tar_path, "r:gz") as tf: tf.extractall(out, filter="data")
                cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
                self.assertIn(f"Commit: {c1}", (cdir / "BASE.txt").read_text(encoding="utf-8"))
                self.assertEqual((cdir / "files" / "race.txt").read_text(encoding="utf-8"), f"{mode}-payload\n")
                rclone = self.tmp / f"f4-clone-{mode}"
                git(self.tmp, "clone", str(bare), str(rclone))
                git(rclone, "fetch", str(out / "bundles" / "lifecycle-platform.bundle"), "+*:refs/backup/*")
                git(rclone, "checkout", "--detach", c1)
                self.assertEqual((rclone / "base-unpushed.txt").read_text(encoding="utf-8"), "u\n")

        # Also test amend between commit-resolve and bundle create: retry resolves new commit.
        shutil.rmtree(self.repos); self.repos.mkdir()
        shutil.rmtree(self.tmp / "origin-lifecycle-platform.git", ignore_errors=True)
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / "unpushed.txt").write_text("v1\n", encoding="utf-8")
        git(repo, "add", "unpushed.txt"); git(repo, "commit", "-m", "v1")
        mod = load_script()
        tar_path = self.tmp / "f4-retry.tar.gz"
        real_run_git = mod.run_git
        fired = False
        new_sha = ""
        def amend_before_bundle(cwd, args, *a, **kw):
            nonlocal fired, new_sha
            if not fired and args[:2] == ["bundle", "create"]:
                fired = True
                (repo / "unpushed.txt").write_text("v2\n", encoding="utf-8")
                git(repo, "add", "unpushed.txt"); git(repo, "commit", "--amend", "-m", "v2")
                new_sha = git(repo, "rev-parse", "HEAD")
            return real_run_git(cwd, args, *a, **kw)
        with mock.patch.object(mod, "run_git", side_effect=amend_before_bundle):
            _, _, _, _, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertTrue(fired)
        self.assertEqual(unread, 0)
        out = self.tmp / "f4-retry-out"
        with tarfile.open(tar_path, "r:gz") as tf: tf.extractall(out, filter="data")
        clone = self.tmp / "f4-retry-clone"
        git(self.tmp, "clone", str(bare), str(clone))
        git(clone, "fetch", str(out / "bundles" / "lifecycle-platform.bundle"), "+*:refs/backup/*")
        git(clone, "checkout", "--detach", new_sha)
        self.assertEqual((clone / "unpushed.txt").read_text(encoding="utf-8"), "v2\n")

    def test_finding5_broken_index_exits_4_partial_unread(self) -> None:
        self.write_work("ws-task-a/keep.txt", "still-copied\n")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        idx = repo / ".git" / "index"
        idx.write_bytes(b"corrupt-index-bytes")
        res = self.run_copy()
        self.assertEqual(res.returncode, 4, res.stderr)
        files, links, worktrees, skipped, named, unread = parse_summary(res.stdout, state="partial")
        self.assertEqual(unread, 1)
        self.assertEqual(files, 1)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        self.assertEqual((out / "work" / "ws-task-a" / "keep.txt").read_text(encoding="utf-8"), "still-copied\n")

    def test_deleted_remote_branch_still_bundled(self) -> None:
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        git(repo, "checkout", "-b", "temp-remote")
        (repo / "temp.txt").write_text("only-on-temp\n", encoding="utf-8")
        git(repo, "add", "temp.txt"); git(repo, "commit", "-m", "temp")
        temp_sha = git(repo, "rev-parse", "HEAD")
        git(repo, "push", "-u", "origin", "temp-remote")
        other = self.tmp / "other-clone"
        git(self.tmp, "clone", str(bare), str(other))
        git(other, "push", "origin", "--delete", "temp-remote")
        # Local repo still has stale refs/remotes/origin/temp-remote!
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        bundle = out / "bundles" / "lifecycle-platform.bundle"
        self.assertTrue(bundle.is_file())
        fresh = self.tmp / "fresh-clone"
        git(self.tmp, "clone", str(bare), str(fresh))
        git(fresh, "bundle", "verify", str(bundle))
        git(fresh, "fetch", str(bundle), "+*:refs/backup/*")
        git(fresh, "checkout", "--detach", temp_sha)
        self.assertEqual((fresh / "temp.txt").read_text(encoding="utf-8"), "only-on-temp\n")

    def test_base_tracked_exclusion_word_kept_new_excluded(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / "ci").mkdir()
        (repo / "ci" / "test_lesson_replay.py").write_text("def test_a(): pass\n", encoding="utf-8")
        git(repo, "add", "ci/test_lesson_replay.py"); git(repo, "commit", "-m", "base tracked")
        git(repo, "push", "origin", "main")
        (repo / "ci" / "test_lesson_replay.py").write_text("def test_a(): assert True\n", encoding="utf-8")
        (repo / "ci" / "test_lesson_new.py").write_text("def test_b(): pass\n", encoding="utf-8")
        (repo / "ci" / "test_lesson_staged.py").write_text("def test_c(): pass\n", encoding="utf-8")
        git(repo, "add", "ci/test_lesson_staged.py")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        files, links, worktrees, skipped, named, unread = parse_summary(res.stdout)
        self.assertEqual((files, worktrees, skipped, named, unread), (1, 1, 0, 2, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        fdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform" / "files"
        self.assertEqual((fdir / "ci" / "test_lesson_replay.py").read_text(encoding="utf-8"), "def test_a(): assert True\n")
        self.assertFalse((fdir / "ci" / "test_lesson_new.py").exists())
        self.assertFalse((fdir / "ci" / "test_lesson_staged.py").exists())

    def test_worktree_changes_limits_index_and_collisions(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / ".gitignore").write_text("*.ignored\n", encoding="utf-8")
        (repo / "del.txt").write_text("remove me\n", encoding="utf-8")
        (repo / "bin.dat").write_bytes(b"\x00\x01\x02\xff\xfe")
        git(repo, "add", ".gitignore", "del.txt", "bin.dat")
        git(repo, "commit", "-m", "fixture base"); git(repo, "push", "origin", "main")
        head_sha = git(repo, "rev-parse", "HEAD")

        wt_dirty = self.tmp / "wt-dirty"
        git(repo, "worktree", "add", "-b", "dirty", str(wt_dirty), head_sha)
        (wt_dirty / "a.txt").write_text("changed\n", encoding="utf-8")
        (wt_dirty / "del.txt").unlink()
        (wt_dirty / "bin.dat").write_bytes(b"\x00\xff\x80\x7f\x01")
        (wt_dirty / "sub").mkdir(); (wt_dirty / "sub/new.txt").write_text("untracked clean\n", encoding="utf-8")
        (wt_dirty / "skip.ignored").write_text("ignored\n", encoding="utf-8")
        (wt_dirty / "wt").mkdir(); (wt_dirty / "wt/bad1.txt").write_text("excluded dir\n", encoding="utf-8")
        (wt_dirty / "wt/bad2.txt").write_text("excluded dir\n", encoding="utf-8")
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

        wt_term = self.tmp / "wt-term-file"
        git(repo, "worktree", "add", "-b", "tp", str(wt_term), head_sha)
        (wt_term / "a.txt").write_text("content for 가상학생갑\n", encoding="utf-8")

        main_idx = repo / ".git" / "index"
        dirty_idx = Path(git(wt_dirty, "rev-parse", "--git-path", "index"))
        if not dirty_idx.is_absolute(): dirty_idx = wt_dirty / dirty_idx
        before_main = (main_idx.read_bytes(), main_idx.stat().st_mtime_ns)
        before_dirty = (dirty_idx.read_bytes(), dirty_idx.stat().st_mtime_ns)

        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual((main_idx.read_bytes(), main_idx.stat().st_mtime_ns), before_main)
        self.assertEqual((dirty_idx.read_bytes(), dirty_idx.stat().st_mtime_ns), before_dirty)
        # Stored: wt-dirty (a.txt, bin.dat, sub/new.txt) + same_1/a.txt + same_2/a.txt = 5
        # Worktrees: wt-dirty, same_1, same_2, wt-term-file = 4
        # Skipped (pupil terms): wt-dirty/term.txt, wt-term-file/a.txt = 2
        # Named (exclusions/kind/size): wt/ (dir counted once), api.key, huge.bin, ext-link = 4
        self.assertEqual(parse_summary(res.stdout), (5, 0, 4, 2, 4, 0))
        for leak in ("가상학생갑", "synth-alpha-01", "term.txt"):
            self.assertNotIn(leak, res.stdout + res.stderr)

        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        croot = out / "changes" / "lifecycle-platform"
        wt_dirs = sorted(p.name for p in croot.iterdir() if p.is_dir())
        self.assertEqual(len(wt_dirs), 4, wt_dirs)
        self.assertIn("wt-dirty", wt_dirs)
        self.assertIn("wt-term-file", wt_dirs)
        self.assertTrue((croot / "wt-term-file" / "BASE.txt").is_file())
        self.assertFalse((croot / "wt-term-file" / "files").exists())
        same_dirs = [d for d in wt_dirs if d not in ("wt-dirty", "wt-term-file")]
        self.assertEqual(len(same_dirs), 2)
        self.assertEqual({(croot / d / "files" / "a.txt").read_text(encoding="utf-8") for d in same_dirs}, {"one\n", "two\n"})
        dirty_files = {str(p.relative_to(croot / "wt-dirty" / "files")) for p in (croot / "wt-dirty" / "files").rglob("*") if p.is_file()}
        self.assertEqual(dirty_files, {"a.txt", "bin.dat", "sub/new.txt"})
        self.assertEqual((croot / "wt-dirty" / "deleted").read_bytes(), b"del.txt\0")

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
        _, _, worktrees, _, _, unread = parse_summary(res.stdout)
        self.assertEqual((worktrees, unread), (1, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        cdir = out / "changes" / "kcpalantir-dashboard" / "kcpalantir-dashboard"
        self.assertTrue((cdir / "BASE.txt").is_file())
        self.assertIn("<<<<<<<", (cdir / "files" / "a.txt").read_text(encoding="utf-8"))

    def test_crash_replay_from_restore_txt(self) -> None:
        shared = "shared-synth-payload\n" * 20
        self.write_work("ws-alpha/shared.txt", shared)
        orig_dir = self.work / "ws-beta"
        self.write_work("ws-beta/shared.txt", shared)
        self.write_work("ws-beta/sub/plan.txt", "beta-plan\n")
        # Identical content in work/ (0644) as executable file in worktree (0755)!
        exec_body = "#!/bin/sh\necho synth\n"
        self.write_work("ws-alpha/script.txt", exec_body)
        os.chmod(self.work / "ws-alpha" / "script.txt", 0o644)

        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / ".gitignore").write_text("*.ignored\n", encoding="utf-8")
        (repo / "remove-me.txt").write_text("gone later\n", encoding="utf-8")
        special_del = "dir with space/삭제\n파일.txt"
        (repo / "dir with space").mkdir()
        (repo / special_del).write_text("delete special\n", encoding="utf-8")
        (repo / "run.sh").write_text("echo old\n", encoding="utf-8")
        os.chmod(repo / "run.sh", 0o644)
        (repo / "cached-keep.txt").write_text("old-cached\n", encoding="utf-8")
        (repo / "staged-rewrite.txt").write_text("old-staged\n", encoding="utf-8")
        (repo / "ignored-keep.ignored").write_text("old-ignored\n", encoding="utf-8")
        (repo / "became-dir").write_text("was-file\n", encoding="utf-8")
        (repo / "became-file" / "sub").mkdir(parents=True)
        (repo / "became-file" / "sub" / "leaf.txt").write_text("was-dir\n", encoding="utf-8")
        for n in ("a*", "ab", "q?", "qb", "br[0]", "br0", ":lead", "lead"):
            (repo / n).write_text(f"body-{n}\n", encoding="utf-8")
        subprocess.run(["git", "--literal-pathspecs", "-C", str(repo), "add", ".gitignore", "remove-me.txt", special_del, "run.sh", "cached-keep.txt", "staged-rewrite.txt", "became-dir", "became-file/sub/leaf.txt", "a*", "ab", "q?", "qb", "br[0]", "br0", ":lead", "lead"], check=True, env={**os.environ, **GIT_ENV})
        git(repo, "add", "-f", "ignored-keep.ignored")
        git(repo, "commit", "-m", "base files")
        git(repo, "push", "origin", "main")

        wt = self.tmp / "wt-invented"
        git(repo, "worktree", "add", "-b", "synth-topic", str(wt))
        (wt / "committed.txt").write_text("unpushed-commit-body\n", encoding="utf-8")
        git(wt, "add", "committed.txt"); git(wt, "commit", "-m", "unpushed synth")
        wt_head = git(wt, "rev-parse", "HEAD")

        # Changed, deleted, added, binary, executable, and space+newline+Korean path (not a term).
        (wt / "a.txt").write_text("edited-in-wt\n", encoding="utf-8")
        (wt / "remove-me.txt").unlink()
        (wt / special_del).unlink()
        (wt / "added.txt").write_text("added-staged\n", encoding="utf-8")
        git(wt, "add", "added.txt")
        (wt / "blob.bin").write_bytes(b"\x00\xff\x10\x20\xfe")
        (wt / "run.sh").write_text(exec_body, encoding="utf-8")
        os.chmod(wt / "run.sh", 0o755)
        special_add = "한글 폴더/space name\n파일.txt"
        (wt / "한글 폴더").mkdir()
        (wt / special_add).write_text("special-content\n", encoding="utf-8")
        # Index-deleted but on disk (including ignored), file->dir, dir->file, and literal pathspecs.
        git(wt, "rm", "--cached", "cached-keep.txt")
        (wt / "cached-keep.txt").write_text("new-cached\n", encoding="utf-8")
        git(wt, "rm", "staged-rewrite.txt")
        (wt / "staged-rewrite.txt").write_text("new-staged\n", encoding="utf-8")
        git(wt, "rm", "--cached", "ignored-keep.ignored")
        (wt / "ignored-keep.ignored").write_text("new-ignored\n", encoding="utf-8")
        (wt / "became-dir").unlink()
        (wt / "became-dir").mkdir()
        (wt / "became-dir" / "child.txt").write_text("now-dir\n", encoding="utf-8")
        shutil.rmtree(wt / "became-file")
        (wt / "became-file").write_text("now-file\n", encoding="utf-8")
        for n in ("a*", "q?", "br[0]", ":lead"):
            (wt / n).unlink()
        # Also stash one commit to verify stashes are excluded and counted in named.
        git(repo, "checkout", "main")
        (repo / "a.txt").write_text("stashed-line\n", encoding="utf-8")
        git(repo, "stash", "push", "-m", "synth stash")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        _, _, _, _, named, unread = parse_summary(res.stdout)
        self.assertEqual((named, unread), (1, 0))
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        crash = self.tmp / "crash"; crash.mkdir(mode=0o700)
        plain = crash / "archive.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        m = re.fullmatch(r"live-copy-[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.tar\.gz\.gpg", enc.name)
        self.assertIsNotNone(m); self.assertTrue(sha256(plain).startswith(m.group(1)))

        with tarfile.open(plain, "r:gz") as tf:
            members = tf.getmembers()
            self.assertGreater(len(members), 0)
            first = members[0]
            self.assertEqual((first.name, first.type, first.mode), ("RESTORE.txt", tarfile.REGTYPE, 0o600))
            for ti in members:
                self.assertEqual((ti.uid, ti.gid, ti.uname, ti.gname), (0, 0, "", ""), ti.name)
            restore_txt = tf.extractfile(first).read().decode("utf-8")

        self.assertLessEqual(len(restore_txt.splitlines()), 42)
        for forbidden in ("gdrive", "rclone", "park-kyungchan", "vps-live-copy-enc", "vps-store-backup-enc"):
            self.assertNotIn(forbidden, restore_txt.lower())
        cmds = [ln.strip() for ln in restore_txt.splitlines() if re.match(r"^\s+(tar|cp|git|while)\s+", ln)]
        self.assertEqual([c.split()[0] for c in cmds], ["tar", "cp", "git", "git", "git", "git", "while", "cp"])

        extract, dest, clone = crash / "extract", crash / "restored-ws-beta", crash / "restored-wt"
        extract.mkdir(mode=0o700)
        cdir = extract / "changes" / "lifecycle-platform" / "wt-invented"
        base_map = {
            "<archive>": str(plain), "<extract>": str(extract), "<dir>": "ws-beta", "<dest>": str(dest),
            "<repo-url>": str(bare), "<clone>": str(clone),
            "<bundle>": str(extract / "bundles" / "lifecycle-platform.bundle"),
            "<files>": str(cdir / "files"), "<deleted>": str(cdir / "deleted"),
        }
        def run_cmd(raw: str) -> None:
            cmd = raw
            for k, v in base_map.items(): cmd = cmd.replace(k, v)
            subprocess.run(["bash", "-c", cmd], check=True, cwd=crash, capture_output=True, text=True)

        run_cmd(cmds[0])
        run_cmd(cmds[1])
        hdr = dict(ln.split(":", 1) for ln in (cdir / "BASE.txt").read_text(encoding="utf-8").splitlines() if ":" in ln)
        hdr = {k.strip(): v.strip() for k, v in hdr.items()}
        self.assertEqual((hdr["Repository"], hdr["Branch"], hdr["Commit"]), ("lifecycle-platform", "synth-topic", wt_head))
        base_map["<commit>"] = hdr["Commit"]
        for raw in cmds[2:]:
            run_cmd(raw)

        def tree_snapshot(root: Path) -> dict[str, tuple[bytes, bool]]:
            return {
                str(p.relative_to(root)): (p.read_bytes(), bool(p.stat().st_mode & stat.S_IXUSR))
                for p in sorted(root.rglob("*"))
                if p.is_file() and ".git" not in p.relative_to(root).parts
            }

        self.assertEqual(tree_snapshot(dest), tree_snapshot(orig_dir))
        self.assertEqual((dest / "shared.txt").stat().st_nlink, 1)
        self.assertEqual(tree_snapshot(clone), tree_snapshot(wt))
        self.assertTrue(bool((clone / "run.sh").stat().st_mode & stat.S_IXUSR))
        stash_ref = subprocess.run(["git", "-C", str(clone), "show-ref", "--verify", "refs/backup/refs/stash"], capture_output=True)
        self.assertNotEqual(stash_ref.returncode, 0)

    def test_untracked_only_detached_header_and_readme_split(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        wt_u = self.tmp / "wt-untracked-only"
        git(repo, "worktree", "add", "--detach", str(wt_u))
        det_head = git(wt_u, "rev-parse", "HEAD")
        (wt_u / "only-new.txt").write_text("fresh\n", encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        cdir = out / "changes" / "lifecycle-platform" / "wt-untracked-only"
        txt = (cdir / "BASE.txt").read_text(encoding="utf-8")
        self.assertIn("Repository: lifecycle-platform", txt)
        self.assertIn("Branch: detached", txt)
        self.assertIn(f"Commit: {det_head}", txt)
        self.assertEqual((cdir / "files" / "only-new.txt").read_text(encoding="utf-8"), "fresh\n")
        self.assertFalse((cdir / "deleted").exists())

        readme = (DEPLOY / "README.md").read_text(encoding="utf-8")
        sec = readme.split("## Restore from the live copy", 1)[1].split("\n## ", 1)[0]
        self.assertIn("RESTORE.txt", sec)
        self.assertIn("vps-live-copy-enc", sec)
        self.assertIn("12 hex", sec)
        self.assertIn("/dev/shm/live-copy-key.", sec)
        self.assertIn("exit 4", readme)
        self.assertNotIn("mktemp -d /dev/shm/live-copy-restore.", sec)
        self.assertNotIn("git apply --binary", sec)

    def test_non_utf8_branch_path_and_remote_name(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        bad_branch = b"refs/heads/br-\xff-ok"
        head = git_b(repo, "rev-parse", "HEAD").strip()
        subprocess.run(["git", "-C", str(repo), "update-ref", bad_branch, head], check=True)
        subprocess.run(["git", "-C", str(repo), "symbolic-ref", b"HEAD", bad_branch], check=True)
        bad_file = os.path.join(os.fsencode(repo), b"bad-\xff-file.txt")
        with open(bad_file, "wb") as bf: bf.write(b"raw-bytes\n")
        res = self.run_copy(extra={"FAKE_RCLONE_NONUTF8": "1"})
        self.assertEqual(res.returncode, 0, res.stderr)
        _, _, worktrees, _, _, unread = parse_summary(res.stdout)
        self.assertEqual((worktrees, unread), (1, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
        self.assertIn(b"Branch: br-\xff-ok\n", (cdir / "BASE.txt").read_bytes())
        found = [os.fsencode(p.relative_to(cdir / "files")) for p in (cdir / "files").rglob("*") if p.is_file()]
        self.assertIn(b"bad-\xff-file.txt", found)

    def test_index_deleted_but_on_disk_wins(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / ".gitignore").write_text("*.ignored\n", encoding="utf-8")
        (repo / "ci").mkdir()
        for rel, body in (("cached.txt", "b1\n"), ("rewritten.txt", "b2\n"), ("ci/test_lesson_kept.py", "b3\n"), ("ignored.ignored", "b4\n")):
            (repo / rel).write_text(body, encoding="utf-8")
        git(repo, "add", ".gitignore", "cached.txt", "rewritten.txt", "ci/test_lesson_kept.py")
        git(repo, "add", "-f", "ignored.ignored")
        git(repo, "commit", "-m", "base tracked")
        git(repo, "rm", "--cached", "cached.txt", "ci/test_lesson_kept.py", "ignored.ignored")
        (repo / "cached.txt").write_text("disk1\n", encoding="utf-8")
        git(repo, "rm", "rewritten.txt")
        (repo / "rewritten.txt").write_text("disk2\n", encoding="utf-8")
        (repo / "ci" / "test_lesson_kept.py").write_text("disk3\n", encoding="utf-8")
        (repo / "ignored.ignored").write_text("disk4\n", encoding="utf-8")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (4, 0, 1, 0, 0, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
        self.assertFalse((cdir / "deleted").exists())
        for rel, want in (("cached.txt", "disk1\n"), ("rewritten.txt", "disk2\n"), ("ci/test_lesson_kept.py", "disk3\n"), ("ignored.ignored", "disk4\n")):
            self.assertEqual((cdir / "files" / rel).read_text(encoding="utf-8"), want)

    def test_branch_name_with_pupil_term_refused(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        git(repo, "checkout", "-b", "feat-가상학생갑-note")
        (repo / "a.txt").write_text("edited\n", encoding="utf-8")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (1, 0, 1, 1, 0, 0))
        self.assertNotIn("가상학생갑", res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        txt = (out / "changes" / "lifecycle-platform" / "lifecycle-platform" / "BASE.txt").read_text(encoding="utf-8")
        self.assertIn("Branch: refused\n", txt)
        self.assertNotIn("가상학생갑", txt)

    def test_review2_stashes_excluded_and_counted_in_named(self) -> None:
        bare, _, _ = self.make_repo("lifecycle-platform", True)
        repo = self.repos / "lifecycle-platform"
        (repo / ".env").write_text("TOKEN=x\n", encoding="utf-8")
        git(repo, "add", ".env")
        git(repo, "stash")
        (repo / "extra-untracked.txt").write_text("SECRET_UNTRACKED=y\n", encoding="utf-8")
        git(repo, "stash", "-u")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        _, _, _, _, named, unread = parse_summary(res.stdout)
        self.assertEqual((named, unread), (2, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restore_txt = (out / "RESTORE.txt").read_text(encoding="utf-8")
        self.assertNotIn("refs/stash", restore_txt)
        self.assertIn("stashes", restore_txt.lower())
        bundle = out / "bundles" / "lifecycle-platform.bundle"
        self.assertTrue(bundle.is_file())
        clone = self.tmp / "stash-check-clone"
        git(self.tmp, "clone", str(bare), str(clone))
        heads = git(clone, "bundle", "list-heads", str(bundle))
        self.assertNotIn("refs/stash", heads)
        git(clone, "fetch", str(bundle), "+*:refs/backup/*")
        for needle in (b"TOKEN=x", b"SECRET_UNTRACKED=y", b".env", b"extra-untracked.txt"):
            r = subprocess.run(["git", "-C", str(clone), "grep", "-F", needle.decode(), "refs/backup/refs/heads/feat"], capture_output=True)
            self.assertNotEqual(r.returncode, 0)
        objs = subprocess.run(["git", "-C", str(clone), "rev-list", "--objects", "--all"], capture_output=True, text=True, check=True).stdout
        self.assertNotIn(".env", objs)
        self.assertNotIn("extra-untracked.txt", objs)

    def test_review2_wt_key_with_term_hashed_and_skipped(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        wt = self.tmp / "가상학생갑-note"
        git(repo, "worktree", "add", "-b", "safe-branch", str(wt))
        (wt / "a.txt").write_text("edited-in-hashed-wt\n", encoding="utf-8")
        want_key = hashlib.sha256(os.fsencode(str(wt))).hexdigest()[:12]
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (1, 0, 1, 1, 0, 0))
        self.assertNotIn("가상학생갑", res.stdout + res.stderr)
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        plain = self.tmp / "wt-key.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        with tarfile.open(plain, "r:gz") as tf:
            names = tf.getnames()
            for n in names:
                self.assertNotIn("가상학생갑", n)
        out = self.restore(enc)
        cdir = out / "changes" / "lifecycle-platform" / want_key
        self.assertEqual((cdir / "files" / "a.txt").read_text(encoding="utf-8"), "edited-in-hashed-wt\n")

    def test_review2_typechange_symlink_to_file_and_file_to_symlink(self) -> None:
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        outside = self.tmp / "outside-target.txt"
        outside.write_text("outside-original\n", encoding="utf-8")
        outside_dir = self.tmp / "outside-dir"
        outside_dir.mkdir()
        (outside_dir / "keep.txt").write_text("outside-dir-original\n", encoding="utf-8")
        (repo / "real_dir").mkdir()
        (repo / "real_dir" / "orig.txt").write_text("real-dir-original\n", encoding="utf-8")
        (repo / "a.txt").write_text("original-a\n", encoding="utf-8")
        (repo / "reg.txt").write_text("orig-reg\n", encoding="utf-8")
        (repo / "b").symlink_to("a.txt")
        (repo / "ext").symlink_to(outside)
        (repo / "b_rm").symlink_to("a.txt")
        (repo / "ext_rm").symlink_to(outside)
        (repo / "ldir").symlink_to("real_dir")
        (repo / "ext_dir").symlink_to(outside_dir)
        git(repo, "add", "a.txt", "reg.txt", "real_dir/orig.txt", "b", "ext", "b_rm", "ext_rm", "ldir", "ext_dir")
        git(repo, "commit", "-m", "symlinks")
        git(repo, "push", "origin", "main")
        (repo / "b").unlink(); (repo / "b").write_text("new\n", encoding="utf-8")
        (repo / "ext").unlink(); (repo / "ext").write_text("new-ext\n", encoding="utf-8")
        git(repo, "rm", "b_rm"); (repo / "b_rm").write_text("new-rm\n", encoding="utf-8")
        git(repo, "rm", "ext_rm"); (repo / "ext_rm").write_text("new-ext-rm\n", encoding="utf-8")
        (repo / "ldir").unlink(); (repo / "ldir").mkdir(); (repo / "ldir" / "f.txt").write_text("dir-file\n", encoding="utf-8")
        git(repo, "rm", "ext_dir"); (repo / "ext_dir").mkdir(); (repo / "ext_dir" / "f.txt").write_text("ext-dir-file\n", encoding="utf-8")
        (repo / "reg.txt").unlink(); (repo / "reg.txt").symlink_to("a.txt")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (6, 0, 1, 0, 1, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restore_txt = (out / "RESTORE.txt").read_text(encoding="utf-8")
        cmds = [ln.strip() for ln in restore_txt.splitlines() if re.match(r"^\s+(tar|cp|git|while)\s+", ln)]
        cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
        hdr = {k.strip(): v.strip() for k, v in (ln.split(":", 1) for ln in (cdir / "BASE.txt").read_text(encoding="utf-8").splitlines() if ":" in ln)}
        clone = self.tmp / "tc-clone"
        base_map = {
            "<repo-url>": str(bare), "<clone>": str(clone), "<commit>": hdr["Commit"],
            "<files>": str(cdir / "files"), "<deleted>": str(cdir / "deleted"),
        }
        for raw in cmds[2:]:
            if "<bundle>" in raw: continue
            if "<deleted>" in raw and not (cdir / "deleted").exists(): continue
            cmd = raw
            for k, v in base_map.items(): cmd = cmd.replace(k, v)
            subprocess.run(["bash", "-c", cmd], check=True, cwd=self.tmp, capture_output=True, text=True)
        self.assertEqual((clone / "a.txt").read_text(encoding="utf-8"), "original-a\n")
        self.assertEqual(outside.read_text(encoding="utf-8"), "outside-original\n")
        self.assertEqual((clone / "real_dir" / "orig.txt").read_text(encoding="utf-8"), "real-dir-original\n")
        self.assertEqual((outside_dir / "keep.txt").read_text(encoding="utf-8"), "outside-dir-original\n")
        for name, body in (("b", "new\n"), ("ext", "new-ext\n"), ("b_rm", "new-rm\n"), ("ext_rm", "new-ext-rm\n")):
            self.assertFalse((clone / name).is_symlink(), name)
            self.assertEqual((clone / name).read_text(encoding="utf-8"), body, name)
        for name, body in (("ldir", "dir-file\n"), ("ext_dir", "ext-dir-file\n")):
            self.assertFalse((clone / name).is_symlink(), name)
            self.assertTrue((clone / name).is_dir(), name)
            self.assertEqual((clone / name / "f.txt").read_text(encoding="utf-8"), body, name)
        self.assertFalse((clone / "reg.txt").is_symlink())
        self.assertEqual((clone / "reg.txt").read_text(encoding="utf-8"), "orig-reg\n")

    def test_review2_clean_worktree_touched_does_not_refresh_index(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        target = repo / "a.txt"
        old = target.stat().st_mtime - 3600
        os.utime(target, (old, old))
        idx = repo / ".git" / "index"
        before = (idx.read_bytes(), idx.stat().st_mtime_ns)
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (0, 0, 0, 0, 0, 0))
        self.assertEqual((idx.read_bytes(), idx.stat().st_mtime_ns), before)

    def test_review2_ls_files_before_diff_catches_commit_race(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        (repo / "new.py").write_text("print('race')\n", encoding="utf-8")
        mod = load_script()
        tar_path = self.tmp / "race-order.tar.gz"
        real_run_git = mod.run_git
        order: list[str] = []
        fired = False
        def hook_run_git(cwd, args, *a, **kw):
            nonlocal fired
            if args and args[0] in ("ls-files", "diff"):
                order.append(str(args[0]))
            res = real_run_git(cwd, args, *a, **kw)
            if not fired and args and args[0] == "ls-files":
                fired = True
                git(repo, "add", "new.py")
                git(repo, "commit", "-m", "race commit new.py")
            return res
        with mock.patch.object(mod, "run_git", side_effect=hook_run_git):
            _, files, _, worktrees, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertTrue(fired)
        self.assertEqual(order[:2], ["ls-files", "diff"])
        self.assertEqual((files, worktrees, unread), (1, 1, 0))
        out = self.tmp / "race-order-out"
        with tarfile.open(tar_path, "r:gz") as tf: tf.extractall(out, filter="data")
        self.assertEqual((out / "changes/lifecycle-platform/lifecycle-platform/files/new.py").read_text(encoding="utf-8"), "print('race')\n")

    def test_review2_untracked_nested_repo_counted_in_named(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        nested = repo / "nested"
        nested.mkdir()
        git(nested, "init", "-b", "main")
        (nested / "n.txt").write_text("nested\n", encoding="utf-8")
        git(nested, "add", "n.txt"); git(nested, "commit", "-m", "nested commit")
        own_wt = repo / "own-wt"
        git(repo, "worktree", "add", "--detach", str(own_wt))
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        _, _, _, _, named, unread = parse_summary(res.stdout)
        self.assertEqual((named, unread), (1, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restore_txt = (out / "RESTORE.txt").read_text(encoding="utf-8")
        self.assertIn("nested repositories", restore_txt.lower())
        self.assertFalse((out / "changes/lifecycle-platform/lifecycle-platform/files/nested").exists())

    def test_review2_open_and_read_errors_count_as_unread(self) -> None:
        live_open = self.write_work("ws-task-a/open-err.txt", "open\n")
        live_read = self.write_work("ws-task-a/read-err.txt", "read\n")
        live_gone = self.write_work("ws-task-a/gone-err.txt", "gone\n")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        wt_open = repo / "wt-open-err.txt"; wt_open.write_text("wo\n", encoding="utf-8")
        wt_read = repo / "wt-read-err.txt"; wt_read.write_text("wr\n", encoding="utf-8")
        mod = load_script()
        tar_path = self.tmp / "io-err.tar.gz"
        real_open = os.open
        real_fdopen = os.fdopen
        def fail_open(path, flags, *a, **kw):
            p = os.fsdecode(path)
            if p == str(live_open) or p == str(wt_open):
                raise PermissionError(errno.EACCES, "denied")
            if p == str(live_gone):
                raise FileNotFoundError(errno.ENOENT, "gone")
            return real_open(path, flags, *a, **kw)
        class FailRead:
            def __init__(self, real_fh): self._fh = real_fh
            def __enter__(self): return self
            def __exit__(self, *a): return self._fh.__exit__(*a)
            def fileno(self): return self._fh.fileno()
            def read(self, n=-1): raise OSError(errno.EIO, "io error")
        def fail_fdopen(fd, mode="r", *a, **kw):
            fh = real_fdopen(fd, mode, *a, **kw)
            if os.path.samefile(fh.fileno(), live_read) or os.path.samefile(fh.fileno(), wt_read):
                return FailRead(fh)
            return fh
        import errno
        with mock.patch("os.open", side_effect=fail_open), mock.patch("os.fdopen", side_effect=fail_fdopen):
            _, files, _, worktrees, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertEqual((files, worktrees, unread), (0, 1, 4))

    def test_review2_rev_list_and_bundle_create_failure_keep_worktree_files(self) -> None:
        for failing_cmd in ("rev-list", "bundle"):
            with self.subTest(failing_cmd=failing_cmd):
                shutil.rmtree(self.repos); self.repos.mkdir()
                shutil.rmtree(self.tmp / "origin-lifecycle-platform.git", ignore_errors=True)
                self.make_repo("lifecycle-platform", True)
                repo = self.repos / "lifecycle-platform"
                head_sha = git(repo, "rev-parse", "HEAD")
                (repo / "a.txt").write_text("saved-despite-bundle-fail\n", encoding="utf-8")
                mod = load_script()
                tar_path = self.tmp / f"fail-{failing_cmd}.tar.gz"
                real_run_git = mod.run_git
                def hook_run_git(cwd, args, *a, **kw):
                    if failing_cmd == "rev-list" and args and args[0] == "rev-list":
                        return 128, b""
                    if failing_cmd == "bundle" and args[:2] == ["bundle", "create"]:
                        return 128, b""
                    return real_run_git(cwd, args, *a, **kw)
                with mock.patch.object(mod, "run_git", side_effect=hook_run_git):
                    _, files, _, worktrees, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
                self.assertEqual((files, worktrees, unread), (1, 1, 1))
                out = self.tmp / f"fail-out-{failing_cmd}"
                if out.exists(): shutil.rmtree(out)
                with tarfile.open(tar_path, "r:gz") as tf:
                    self.assertNotIn("bundles/lifecycle-platform.bundle", tf.getnames())
                    tf.extractall(out, filter="data")
                cdir = out / "changes" / "lifecycle-platform" / "lifecycle-platform"
                self.assertIn(f"Commit: {head_sha}", (cdir / "BASE.txt").read_text(encoding="utf-8"))
                self.assertEqual((cdir / "files" / "a.txt").read_text(encoding="utf-8"), "saved-despite-bundle-fail\n")

    def test_review2_restore_txt_names_bash(self) -> None:
        mod = load_script()
        self.assertIn("bash", mod.RESTORE_TXT.lower())
        self.assertNotIn("refs/stash", mod.RESTORE_TXT)
        self.assertIn("stashes", mod.RESTORE_TXT.lower())
        self.assertIn("nested repositories", mod.RESTORE_TXT.lower())

    def test_review3_unix_socket_counts_as_named_not_unread(self) -> None:
        self.write_work("ws-task-a/keep.txt", "ok\n")
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        socks = []
        old_cwd = os.getcwd()
        try:
            for path in (self.work / "ws-task-a" / "live.sock", repo / "wt.sock"):
                s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                socks.append(s)
                os.chdir(path.parent)
                try: s.bind(path.name)
                finally: os.chdir(old_cwd)
            res = self.run_copy()
        finally:
            for s in socks: s.close()
        self.assertEqual(res.returncode, 0, res.stderr)
        # git ls-files -o ignores Unix sockets, so only work/ws-task-a/live.sock is counted in named.
        self.assertEqual(parse_summary(res.stdout), (1, 0, 0, 0, 1, 0))

    def test_review3_walk_onerror_counts_unreadable_dir_as_unread(self) -> None:
        self.write_work("ws-task-a/keep.txt", "ok\n")
        denied_dir = self.work / "ws-task-a" / "denied"
        gone_dir = self.work / "ws-task-a" / "gone"
        notdir = self.work / "ws-task-a" / "notdir"
        for d in (denied_dir, gone_dir, notdir): d.mkdir()
        mod = load_script()
        tar_path = self.tmp / "walk-err.tar.gz"
        real_scandir = os.scandir
        def patched_scandir(path="."):
            p = os.fsdecode(path)
            if p == str(denied_dir): raise PermissionError(errno.EACCES, "denied", p)
            if p == str(gone_dir): raise FileNotFoundError(errno.ENOENT, "gone", p)
            if p == str(notdir): raise NotADirectoryError(errno.ENOTDIR, "not a directory", p)
            return real_scandir(path)
        with mock.patch("os.scandir", side_effect=patched_scandir):
            _, files, _, _, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertEqual((files, unread), (1, 1))

if __name__ == "__main__": unittest.main()
