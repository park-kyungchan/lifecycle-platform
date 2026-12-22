"""Tests of scripts/ap-live-copy and deploy/ap-live-copy.{service,timer}."""
import hashlib, json, os, re, shutil, subprocess, tarfile, tempfile, unittest
from pathlib import Path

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

    def run_copy(self, extra=None):
        env = {**os.environ, "PATH": f"{self.bin_dir}:{os.environ['PATH']}", "FAKE_REMOTE_ROOT": str(self.remote), "AP_BACKUP_CONFIG": str(self.cfg), **(extra or {})}
        return subprocess.run(["python3", "-I", "-B", str(SCRIPT), "--work", str(self.work), "--repos", str(self.repos), "--state", str(self.state)], capture_output=True, text=True, env=env)

    def restore(self, enc: Path) -> Path:
        self.assertFalse(enc.read_bytes().startswith(b"\x1f\x8b"))
        plain, out = self.tmp / "restored.tar.gz", self.tmp / "extracted"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        m = re.fullmatch(r"live-copy-[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.tar\.gz\.gpg", enc.name)
        self.assertIsNotNone(m); self.assertTrue(sha256(plain).startswith(m.group(1)))
        with tarfile.open(plain, "r:gz") as tf: tf.extractall(out, filter="data")
        return out

    def make_repo(self, name: str, unpushed: bool) -> tuple[Path, str]:
        bare, repo = self.tmp / f"origin-{name}.git", self.repos / name; bare.mkdir()
        git(bare, "init", "--bare", "-b", "main"); git(self.repos, "clone", str(bare), name)
        (repo / "a.txt").write_text("base\n", encoding="utf-8"); git(repo, "add", "a.txt"); git(repo, "commit", "-m", "base"); git(repo, "push", "-u", "origin", "main")
        if unpushed: git(repo, "checkout", "-b", "feat"); (repo / "b.txt").write_text("local\n", encoding="utf-8"); git(repo, "add", "b.txt"); git(repo, "commit", "-m", "unpushed")
        return bare, git(repo, "rev-parse", "HEAD")

    def write_work(self, rel: str, body: str = "x\n") -> Path:
        p = self.work / rel; p.parent.mkdir(parents=True, exist_ok=True); p.write_text(body, encoding="utf-8"); return p

    def test_synthetic_tree_and_unpushed_bundle_restore_with_equal_hashes(self) -> None:
        want = {r: sha256(self.write_work(r, b)) for r, b in {"task-a/notes.md": "hello\n", "task-a/sub/data.json": '{"ok":1}\n', "task-b/secret-scan-notes.md": "doc\n"}.items()}
        bare, unpushed_sha = self.make_repo("alpha", True); self.make_repo("clean", False)
        self.assertEqual(self.run_copy().returncode, 0)
        folder = self.remote / "gdrive-lifecycle" / "vps-live-copy-enc"; self.assertFalse((self.remote / "gdrive-lifecycle" / "vps-store-backup-enc").exists())
        out = self.restore(next(folder.iterdir()))
        self.assertEqual({str(p.relative_to(out / "work")): sha256(p) for p in (out / "work").rglob("*") if p.is_file()}, want)
        bundle = out / "bundles" / "alpha.bundle"; self.assertTrue(bundle.is_file()); self.assertFalse((out / "bundles" / "clean.bundle").exists())
        clone = self.tmp / "restore-clone"; git(self.tmp, "clone", str(bare), str(clone))
        git(clone, "bundle", "verify", str(bundle)); git(clone, "fetch", str(bundle), "refs/heads/feat:refs/heads/feat"); self.assertEqual(git(clone, "rev-parse", "refs/heads/feat"), unpushed_sha)

    def test_each_exclusion(self) -> None:
        outside = self.tmp / "outside.txt"; outside.write_text("no\n", encoding="utf-8"); self.write_work("task-a/keep.txt", "keep\n")
        cases = {"wt": ("task-a/wt/a.rs",), "target": ("task-a/target/b",), "node_modules": ("task-a/node_modules/c.js",), "edu": ("edu-lessons/s.md", "edu-bak.tgz"), "phone": ("phone-ops/p.txt",), "private": ("private/d.txt", "task-a/private/n.txt"), "env": ("task-a/.env", "task-a/.env.local", "task-a/app.env"), "credential": ("task-a/credentials.json", "task-a/service-account.json", "task-a/client_secret_1.json", "task-a/api.key", "task-a/cert.pem", "task-a/bot.token", "task-a/rclone.conf", "task-a/id_ed25519", "task-a/.netrc")}
        for rel in (r for ps in cases.values() for r in ps): self.write_work(rel)
        (self.work / "task-a" / "link.txt").symlink_to(outside); self.make_repo("phone-harness", True); self.make_repo("edu-private", True)
        self.assertEqual(self.run_copy().returncode, 0)
        restored = {str(p.relative_to(out / "work")) for out in (self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())),) for p in (out / "work").rglob("*") if p.is_file()}
        for kind, paths in cases.items():
            with self.subTest(exclusion=kind): self.assertTrue(all(r not in restored for r in paths))
        self.assertEqual(restored, {"task-a/keep.txt"}); self.assertFalse((self.tmp / "extracted" / "bundles").exists())

    def test_keeps_seven_failed_upload_and_units(self) -> None:
        folder = self.remote / "gdrive-lifecycle" / "vps-live-copy-enc"; folder.mkdir(parents=True)
        seeded = [f"live-copy-2026010{d}T035000Z-{'a' * 12}.tar.gz.gpg" for d in range(1, 9)]
        for n in (*seeded, "keep-me.txt"): (folder / n).write_bytes(b"old")
        self.write_work("task-a/a.txt")
        for env, code in (({"FAKE_RCLONE_FAIL": "copyto"}, "remote_copy_failed"), ({"FAKE_RCLONE_FAIL": "lsf"}, "remote_list_failed"), ({"FAKE_RCLONE_BAD_MD5": "1"}, "remote_verify_failed"), ({"FAKE_RCLONE_FAIL": "deletefile"}, "remote_prune_failed")):
            res = self.run_copy(env); self.assertEqual(res.returncode, 3, res.stderr); self.assertIn(code, res.stderr)
            if code != "remote_prune_failed": self.assertTrue(all((folder / n).exists() for n in seeded))
        self.assertEqual(self.run_copy({"AP_BACKUP_CONFIG": str(self.tmp / "missing.json")}).returncode, 2); self.assertEqual(self.run_copy().returncode, 0)
        names = sorted(p.name for p in folder.iterdir()); copies = [n for n in names if n.startswith("live-copy-")]
        self.assertEqual(len(copies), 7); self.assertIn("keep-me.txt", names); self.assertNotIn(seeded[0], copies); self.assertNotIn(seeded[1], copies)
        svc, tmr = (DEPLOY / "ap-live-copy.service").read_text(encoding="utf-8").splitlines(), (DEPLOY / "ap-live-copy.timer").read_text(encoding="utf-8").splitlines()
        self.assertIn("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-live-copy", svc)
        self.assertFalse(any(l.startswith("Environment=ONT_ROLE=") for l in svc)); self.assertIn("ProtectSystem=full", svc); self.assertTrue(any(l.startswith("OnCalendar=*-*-* ") for l in tmr))

if __name__ == "__main__": unittest.main()
