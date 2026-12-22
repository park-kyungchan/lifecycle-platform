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

if __name__ == "__main__": unittest.main()
