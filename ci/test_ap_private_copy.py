"""Tests of scripts/ap-private-copy, host/private-copy.json, and deploy/ap-private-copy.{service,timer}."""
import json, os, shutil, sqlite3, subprocess, sys, tarfile, tempfile, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-private-copy"
CONFIG = REPO / "host" / "private-copy.json"
DEPLOY = REPO / "deploy"

FAKE_RCLONE = """#!/usr/bin/env python3
import os, shutil, sys
root = os.environ["FAKE_REMOTE_ROOT"]
log = os.environ.get("FAKE_RCLONE_LOG")
if log:
    with open(log, "a", encoding="utf-8") as fh:
        fh.write(" ".join(sys.argv[1:]) + "\\n")
cmd = sys.argv[1]
def path(spec):
    return os.path.join(root, *spec.split(":", 1))
if cmd == "copyto":
    args = [a for a in sys.argv[2:] if not a.startswith("-")]
    immutable = "--immutable" in sys.argv[2:]
    src, dst = args[0], args[1]
    if ":" in dst:
        if os.environ.get("FAKE_RCLONE_FAIL_UPLOAD"):
            sys.exit(1)
        out = path(dst)
        if immutable and os.path.exists(out):
            sys.exit(1)
        os.makedirs(os.path.dirname(out), exist_ok=True)
        shutil.copy2(src, out)
    else:
        if os.environ.get("FAKE_RCLONE_BAD_READBACK"):
            with open(dst, "wb") as fh:
                fh.write(b"corrupted-bytes")
            sys.exit(0)
        shutil.copy2(path(src), dst)
elif cmd == "lsf":
    d = path(sys.argv[-1])
    if os.path.isdir(d):
        for n in sorted(os.listdir(d)):
            if os.path.isfile(os.path.join(d, n)):
                print(n)
elif cmd == "deletefile":
    os.remove(path(sys.argv[2]))
else:
    sys.exit(2)
"""

FAKE_GCLOUD = """#!/usr/bin/env python3
import os, sys
if sys.argv[1:5] == ["secrets", "versions", "access", "latest"]:
    sys.stdout.buffer.write(open(os.environ["FAKE_PRIV_KEY"], "rb").read())
    sys.exit(0)
sys.exit(2)
"""

FAKE_TAR_WRAPPER = """#!/usr/bin/env python3
import os, sys
state = os.environ["FAKE_TAR_STATE"]
mode = os.environ["FAKE_TAR_MODE"]
count = int(open(state).read()) + 1 if os.path.exists(state) else 1
open(state, "w").write(str(count))
if mode == "fail":
    sys.exit(2)
if mode == "change_once" and count == 1:
    with open(os.environ["FAKE_TARGET_FILE"], "wb") as fh:
        fh.write(b"changed-content-v2")
real_tar = os.environ["REAL_TAR"]
os.execv(real_tar, [real_tar, *sys.argv[1:]])
"""

R52_LINES = (
    "NoNewPrivileges=yes",
    "ProtectKernelModules=yes",
    "ProtectKernelLogs=yes",
    "ProtectKernelTunables=yes",
    "ProtectControlGroups=yes",
    "ProtectHostname=yes",
    "LockPersonality=yes",
    "RestrictRealtime=yes",
    "RestrictSUIDSGID=yes",
    "SystemCallArchitectures=native",
    "ProtectSystem=full",
)


def make_throwaway_key(base: Path) -> tuple[Path, Path]:
    gnupg = base / "keygen"
    gnupg.mkdir(mode=0o700)
    env = {**os.environ, "GNUPGHOME": str(gnupg)}
    spec = (
        "%no-protection\n"
        "Key-Type: RSA\n"
        "Key-Length: 2048\n"
        "Name-Real: synthetic-private-copy-test\n"
        "Name-Email: test@example.invalid\n"
        "Expire-Date: 0\n"
        "%commit\n"
    )
    subprocess.run(["gpg", "--batch", "--gen-key"], input=spec.encode("utf-8"), env=env, check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    pub = base / "pub.asc"
    priv = base / "priv.asc"
    pub.write_bytes(subprocess.run(["gpg", "--batch", "--armor", "--export"], env=env, check=True, capture_output=True).stdout)
    priv.write_bytes(subprocess.run(["gpg", "--batch", "--armor", "--export-secret-keys"], env=env, check=True, capture_output=True).stdout)
    subprocess.run(["gpgconf", "--homedir", str(gnupg), "--kill", "gpg-agent"], stderr=subprocess.DEVNULL)
    shutil.rmtree(gnupg, ignore_errors=True)
    return pub, priv


def make_exe(path: Path, body: str) -> Path:
    path.write_text(body, encoding="utf-8")
    path.chmod(0o755)
    return path


class PrivateCopyTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls._key_tmp = tempfile.TemporaryDirectory(prefix="pcopy-key.")
        cls.pub, cls.priv = make_throwaway_key(Path(cls._key_tmp.name))
        cls.real_tar = shutil.which("tar")
        assert cls.real_tar is not None

    @classmethod
    def tearDownClass(cls) -> None:
        cls._key_tmp.cleanup()

    def setUp(self) -> None:
        self._tmp = tempfile.TemporaryDirectory(prefix="pcopy-test.")
        self.root = Path(self._tmp.name)
        self.bin_dir = self.root / "bin"
        self.bin_dir.mkdir()
        make_exe(self.bin_dir / "rclone", FAKE_RCLONE)
        make_exe(self.bin_dir / "gcloud", FAKE_GCLOUD)
        self.remote = self.root / "remote"
        self.rclone_log = self.root / "rclone.log"
        self.work = self.root / "work"
        self.tools = self.root / "tools"
        self.edu = self.work / "edu-lessons"
        self.small = self.root / "small-tree"
        self.edu.mkdir(parents=True)
        self.small.mkdir(parents=True)
        self.tools.mkdir(parents=True)
        self.secret_fname = "confidential-lesson-name-9876.txt"
        (self.edu / self.secret_fname).write_text("synthetic-secret-body-4321\n", encoding="utf-8")
        (self.edu / "credentials.json").write_text('{"k":"never-copy"}\n', encoding="utf-8")
        (self.small / "card-data.bin").write_bytes(b"hello-world")
        os.symlink("card-data.bin", self.small / "card-link")
        self.db = self.root / "cache.sqlite"
        con = sqlite3.connect(self.db)
        con.execute("CREATE TABLE items (id INTEGER PRIMARY KEY, val TEXT)")
        con.execute("INSERT INTO items VALUES (1, 'alpha')")
        con.commit()
        con.close()
        self.cfg_path = self.root / "private-copy.json"
        self.write_cfg()

    def tearDown(self) -> None:
        self._tmp.cleanup()

    def write_cfg(self, copy_sets=None, made_again=None) -> None:
        if copy_sets is None:
            copy_sets = {
                "edu-lessons": {"trees": [str(self.edu)], "databases": []},
                "small": {"trees": [str(self.small)], "databases": [str(self.db)]},
            }
        self.cfg_path.write_text(json.dumps({"copy": copy_sets, "made_again": made_again or {}}), encoding="utf-8")

    def run_copy(self, extra_args=(), extra_env=None) -> subprocess.CompletedProcess[str]:
        env = {
            **os.environ,
            "PATH": f"{self.bin_dir}:{os.environ['PATH']}",
            "FAKE_REMOTE_ROOT": str(self.remote),
            "FAKE_RCLONE_LOG": str(self.rclone_log),
            "FAKE_PRIV_KEY": str(self.priv),
        }
        if extra_env:
            env.update(extra_env)
        cmd = [
            sys.executable, "-I", "-B", str(SCRIPT),
            "--config", str(self.cfg_path),
            "--recipient", str(self.pub),
            "--dest", "fake:vps-private-copy-enc",
            "--work-root", str(self.work),
            "--tools-root", str(self.tools),
            "--retry-wait", "0",
            *extra_args,
        ]
        return subprocess.run(cmd, env=env, capture_output=True, text=True, check=False)

    def decrypt_member_names(self, enc_path: Path) -> list[str]:
        with tempfile.TemporaryDirectory(prefix="pcopy-dec.") as td:
            home = Path(td) / "g"
            home.mkdir(mode=0o700)
            env = {**os.environ, "GNUPGHOME": str(home)}
            try:
                subprocess.run(["gpg", "--batch", "--no-tty", "--quiet", "--import", str(self.priv)], env=env, check=True)
                gp = subprocess.Popen(["gpg", "--batch", "--no-tty", "--quiet", "--decrypt", str(enc_path)], env=env, stdout=subprocess.PIPE)
                zp = subprocess.Popen(["zstd", "-dqc"], stdin=gp.stdout, stdout=subprocess.PIPE)
                assert gp.stdout is not None and zp.stdout is not None
                gp.stdout.close()
                raw = zp.stdout.read()
                zp.stdout.close()
                self.assertEqual(gp.wait(), 0)
                self.assertEqual(zp.wait(), 0)
            finally:
                subprocess.run(["gpgconf", "--homedir", str(home), "--kill", "gpg-agent"], stderr=subprocess.DEVNULL)
            tar_file = Path(td) / "out.tar"
            tar_file.write_bytes(raw)
            with tarfile.open(tar_file, "r:") as tf:
                return tf.getnames()

    # spec: specs/ap/archive.md#R66
    def test_round_trip_equals_and_no_file_name_in_output(self) -> None:
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        combined = res.stdout + res.stderr
        self.assertNotIn(self.secret_fname, combined)
        self.assertNotIn("synthetic-secret-body-4321", combined)
        self.assertNotIn("credentials.json", combined)
        self.assertNotIn("card-data.bin", combined)
        self.assertIn("edu-lessons: sent ", res.stdout)
        self.assertIn("1 of 1 files equal; 1 credential-like files left out", res.stdout)
        self.assertIn("small: sent ", res.stdout)
        self.assertIn("3 of 3 files equal; 0 credential-like files left out", res.stdout)
        folder = self.remote / "fake" / "vps-private-copy-enc"
        edu_enc = next(p for p in folder.iterdir() if p.name.startswith("edu-lessons-"))
        names = self.decrypt_member_names(edu_enc)
        self.assertTrue(any(n.endswith(self.secret_fname) for n in names))
        self.assertFalse(any(n.endswith("credentials.json") for n in names))

    # spec: specs/ap/archive.md#R66
    def test_file_changing_mid_tar_is_taken_again(self) -> None:
        target = self.edu / self.secret_fname
        state = self.root / "tar.count"
        make_exe(self.bin_dir / "tar", FAKE_TAR_WRAPPER)
        res = self.run_copy(
            extra_args=("--set", "edu-lessons"),
            extra_env={
                "FAKE_TAR_STATE": str(state),
                "FAKE_TAR_MODE": "change_once",
                "FAKE_TARGET_FILE": str(target),
                "REAL_TAR": self.real_tar,
            },
        )
        self.assertEqual(res.returncode, 0, res.stderr)
        # Two archive-create calls (attempt 1 mutated the file, attempt 2 succeeded) plus one unpack call.
        self.assertEqual(int(state.read_text()), 3)
        self.assertEqual(target.read_bytes(), b"changed-content-v2")
        self.assertNotIn(self.secret_fname, res.stdout + res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_tar_failure_sends_nothing_and_says_so(self) -> None:
        state = self.root / "tar.count"
        make_exe(self.bin_dir / "tar", FAKE_TAR_WRAPPER)
        res = self.run_copy(
            extra_args=("--set", "edu-lessons"),
            extra_env={
                "FAKE_TAR_STATE": str(state),
                "FAKE_TAR_MODE": "fail",
                "FAKE_TARGET_FILE": str(self.edu / self.secret_fname),
                "REAL_TAR": self.real_tar,
            },
        )
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("edu-lessons: nothing sent: tar ended 2", res.stderr)
        self.assertNotIn(self.secret_fname, res.stdout + res.stderr)
        self.assertFalse((self.remote / "fake" / "vps-private-copy-enc").exists())

    # spec: specs/ap/archive.md#R66
    def test_planted_gap_directory_exits_one_after_copy(self) -> None:
        planted = self.tools / "unlisted-tool"
        planted.mkdir()
        (self.work / "ws-allowed-by-live-copy").mkdir()
        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("edu-lessons: sent ", res.stdout)
        self.assertIn("small: sent ", res.stdout)
        self.assertIn("gap 1 uncovered:", res.stderr)
        self.assertIn(str(planted), res.stderr)
        self.assertNotIn("ws-allowed-by-live-copy", res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_retention_deletes_only_fifteenth_oldest_and_nothing_on_bad_readback(self) -> None:
        folder = self.remote / "fake" / "vps-private-copy-enc"
        folder.mkdir(parents=True)
        for day in range(1, 15):
            (folder / f"edu-lessons-202611{day:02d}T000000Z.tar.zst.gpg").write_bytes(b"old")
        unrelated = folder / "edu-lessons-manual-keep.tar.zst.gpg"
        other_set = folder / "small-20261001T000000Z.tar.zst.gpg"
        unrelated.write_bytes(b"keep")
        other_set.write_bytes(b"keep")

        bad = self.run_copy(extra_args=("--set", "edu-lessons"), extra_env={"FAKE_RCLONE_BAD_READBACK": "1"})
        self.assertNotEqual(bad.returncode, 0)
        self.assertIn("readback_mismatch", bad.stderr)
        self.assertTrue((folder / "edu-lessons-20261101T000000Z.tar.zst.gpg").exists())
        log_text = self.rclone_log.read_text() if self.rclone_log.exists() else ""
        self.assertNotIn("deletefile", log_text)
        # Remove the failed upload so the next immutable upload creates a clean 15th copy.
        for p in list(folder.iterdir()):
            if p.name.startswith("edu-lessons-202612"):
                p.unlink()

        ok = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertFalse((folder / "edu-lessons-20261101T000000Z.tar.zst.gpg").exists())
        for day in range(2, 15):
            self.assertTrue((folder / f"edu-lessons-202611{day:02d}T000000Z.tar.zst.gpg").exists())
        self.assertTrue(unrelated.exists())
        self.assertTrue(other_set.exists())

    # spec: specs/ap/archive.md#R66
    def test_missing_source_and_forbidden_paths_refused(self) -> None:
        self.write_cfg(copy_sets={"edu-lessons": {"trees": [str(self.root / "nope")], "databases": []}})
        res = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("edu-lessons: missing_source", res.stderr)

        for bad_path in ("/etc/line-gateway/env", "/var/lib/studio", "/var/lib/phoneagent/data"):
            self.write_cfg(copy_sets={"edu-lessons": {"trees": [bad_path], "databases": []}})
            res = self.run_copy(extra_args=("--set", "edu-lessons"))
            self.assertEqual(res.returncode, 2)
            self.assertIn("forbidden_path_configured", res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_config_and_systemd_units(self) -> None:
        cfg = json.loads(CONFIG.read_text(encoding="utf-8"))
        self.assertEqual(set(cfg.keys()), {"copy", "made_again"})
        self.assertEqual(cfg["copy"]["edu-lessons"], {"trees": ["/root/workspace/work/edu-lessons"], "databases": []})
        self.assertEqual(
            cfg["copy"]["small"],
            {
                "trees": [
                    "/var/lib/academy-read/edu-ops/cards",
                    "/var/lib/gang-a/runner",
                    "/var/lib/gang-a/service",
                    "/var/lib/line-gateway/media",
                    "/root/workspace/tools/line-gateway/.git",
                ],
                "databases": [
                    "/var/lib/academy-read/edu-ops/edu-ops-cache.sqlite",
                    "/var/lib/academy-read/edu-ops-print/print-queue.sqlite",
                    "/var/lib/line-gateway/queue.sqlite",
                ],
            },
        )
        svc = (DEPLOY / "ap-private-copy.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-private-copy.timer").read_text(encoding="utf-8")
        for line in R52_LINES:
            self.assertEqual(svc.splitlines().count(line), 1, line)
        self.assertIn("Slice=night.slice", svc)
        self.assertIn("TemporaryFileSystem=/dev/shm:size=4G,mode=0700", svc)
        self.assertNotIn("CPUQuota=", svc)
        self.assertNotIn("ONT_ROLE=", svc)
        self.assertIn("OnCalendar=*-*-* 18:40:00 UTC", tmr)


if __name__ == "__main__":
    unittest.main()
