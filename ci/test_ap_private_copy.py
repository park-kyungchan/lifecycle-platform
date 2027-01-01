"""Tests of scripts/ap-private-copy, host/private-copy.json, and deploy/ap-private-copy.{service,timer}."""
import errno, fcntl, importlib.machinery, importlib.util, json, os, shutil, sqlite3, subprocess, sys, tarfile, tempfile, time, unittest
from pathlib import Path
from unittest import mock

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
        fail_set = os.environ.get("FAKE_RCLONE_FAIL_SET")
        if os.environ.get("FAKE_RCLONE_FAIL_UPLOAD") or (fail_set and os.path.basename(dst.split(":", 1)[1]).startswith(fail_set + "-")):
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

FAKE_DOCKER = """#!/usr/bin/env python3
import os, sys
fail, args = os.environ.get("FAKE_DOCKER_FAIL"), sys.argv[1:]
if args == ["exec", "box", "pg_dump", "-w", "-U", "usr", "-Fc", "base"]:
    sys.stdout.write("" if fail == "empty" else "dump of usr base"); sys.exit(fail == "pg_dump")
if args == ["exec", "-i", "box", "pg_restore", "-f", "/dev/null"]:
    sys.exit(fail == "pg_restore" or sys.stdin.read() not in ("dump of usr base", ""))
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
        self.archive = self.root / "archive"
        self.programs = self.root / "programs.json"
        self.edu = self.work / "edu-lessons"
        self.small = self.root / "small-tree"
        self.edu.mkdir(parents=True)
        self.small.mkdir(parents=True)
        self.tools.mkdir(parents=True)
        self.archive.mkdir()
        self.write_programs(host="open")
        (self.work / "host").mkdir()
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

    def write_programs(self, **copies) -> None:
        self.programs.write_text(json.dumps([{"name": n, "directory": str(self.work / n), "also": [], "intent": n, "repositories": [], "data": "pupils" if n == "studio" else "none", "copy": c} for n, c in copies.items()]), encoding="utf-8")

    def write_cfg(self, copy_sets=None, left_out=None, real=None) -> None:
        if copy_sets is None:
            copy_sets = {
                "edu-lessons": {"trees": [str(self.edu)], "databases": []},
                "small": {"trees": [str(self.small)], "databases": [str(self.db)]},
            }
        self.cfg_path.write_text(json.dumps({"copy": copy_sets, "left_out": left_out or {}, **({} if real is None else {"real": real})}), encoding="utf-8")

    def run_copy(self, extra_args=(), extra_env=None, lock_file=None) -> subprocess.CompletedProcess[str]:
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
            "--archive-root", str(self.archive),
            "--tools-root", str(self.tools),
            "--programs", str(self.programs),
            "--lock-file", str(lock_file or (self.root / "ap-private-copy.lock")),
            "--retry-wait", "0",
            *extra_args,
        ]
        return subprocess.run(cmd, env=env, capture_output=True, text=True, check=False)

    def decrypt_members(self, enc_path: Path) -> dict[str, bytes]:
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
                return {m.name: (tf.extractfile(m).read() if m.isfile() else b"") for m in tf.getmembers()}

    def decrypt_member_names(self, enc_path: Path) -> list[str]:
        return list(self.decrypt_members(enc_path))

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
        folder = self.remote / "fake" / "vps-private-copy-enc"
        edu_enc = next(p for p in folder.iterdir() if p.name.startswith("edu-lessons-"))
        members = self.decrypt_members(edu_enc)
        matched = [body for name, body in members.items() if name.endswith(self.secret_fname)]
        self.assertEqual(matched, [b"changed-content-v2"])
        self.assertFalse(any(name.endswith("credentials.json") for name in members))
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
        (planted / "active.txt").write_text("live", encoding="utf-8")
        stale = self.tools / "stale-tool"
        stale.mkdir()
        old_file = stale / "old.txt"
        old_file.write_text("old", encoding="utf-8")
        old_ts = time.time() - 15 * 86400
        os.utime(old_file, (old_ts, old_ts))
        skip_only = self.tools / "skip-only-tool"
        for sub in (".git", "node_modules", "target", ".venv", "wt"):
            d = skip_only / sub
            d.mkdir(parents=True)
            (d / "recent.txt").write_text("fresh", encoding="utf-8")
        (self.tools / "empty-tool").mkdir()
        for ok_name in ("ws-allowed-by-live-copy", "lc-platform-work", "learn-linux"):
            d = self.work / ok_name
            d.mkdir()
            (d / "note.txt").write_text("ok", encoding="utf-8")
        blocked = self.work / "lc-edu-bad"
        blocked.mkdir()
        (blocked / "note.txt").write_text("no", encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("edu-lessons: sent ", res.stdout)
        self.assertIn("small: sent ", res.stdout)
        self.assertIn("gap 2 uncovered:", res.stderr)
        self.assertIn(str(planted), res.stderr)
        self.assertIn("<academy directory>", res.stderr)
        self.assertNotIn("lc-edu-bad", res.stderr)
        for absent in ("stale-tool", "skip-only-tool", "empty-tool", "ws-allowed-by-live-copy", "lc-platform-work", "learn-linux"):
            self.assertNotIn(absent, res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_programs_real_and_gaps_of_the_archive(self) -> None:
        self.write_programs(host="open", learning="private", academy="private")
        self.write_cfg(copy_sets={"edu-lessons": {"trees": [str(self.edu)], "databases": []}},
                       left_out={str(self.work / "academy"): "waits for the owner: asked", str(self.work / "edu-named"): "not copied: asked"})
        old = time.time() - 90 * 86400
        for rel in ("work/learning/notes.md", "work/learning/try/a/Real/rows.json", "work/learning/real/rows.json", "work/edu-lessons/real/rows.json",
                    "archive/learning-unit/notes.md", "work/host/a.md", "work/academy/a.md", "archive/academy-exam/a.md", "archive/edu-named/a.md",
                    "archive/content-report/a.md", "archive/unknown.sqlite", "archive/edu-unknown/a.md", "work/foreign/a.md"):
            path = self.root / rel
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text(rel, encoding="utf-8"); os.utime(path, (old, old))
        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertRegex(res.stdout, r"learning: sent .* 2 of 2 files equal")
        self.assertRegex(res.stdout, r"edu-lessons: sent .* 1 of 1 files equal")
        self.assertIn("gap 3 uncovered:", res.stderr)
        for gap in (str(self.work / "foreign"), str(self.archive / "unknown.sqlite"), "<academy directory>"):
            self.assertIn(gap, res.stderr)
        # Left out and in no copy: named every night, with every place whose real/ holds a file
        said = next(line for line in res.stdout.splitlines() if line.startswith("private-copy: in no copy"))
        self.assertEqual(said, "private-copy: in no copy, 5 named: " + ", ".join((
            str(self.work / "academy"), f"{self.edu} (below real/)", f"{self.work / 'learning'} (below real/)", "<academy directory>", str(self.archive / "edu-named"))))

        shutil.rmtree(self.work / "learning")  # its finished outcome is still there
        self.assertIn("learning: missing_source (tree)", self.run_copy(extra_args=("--set", "learning")).stderr)
        shutil.rmtree(self.archive / "learning-unit")
        self.assertIn("learning: missing_source (tree)", self.run_copy(extra_args=("--set", "learning")).stderr)
        # A home that is not there yet: the set takes the others, without their worktrees, and the run names it
        rows = json.loads(self.programs.read_text(encoding="utf-8")); rows[1]["also"] = [str(self.work / "older")]
        self.programs.write_text(json.dumps(rows), encoding="utf-8")
        for rel in ("a.md", "wt/one/a.rs"):
            path = self.work / "older" / rel
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text(rel, encoding="utf-8")
        shutil.rmtree(self.remote / "fake")  # a copy of the same second has the same name, and --immutable refuses it
        one = self.run_copy(extra_args=("--set", "learning"))
        self.assertRegex(one.stdout, r"learning: sent .* 1 of 1 files equal")
        self.assertIn(f"{self.work / 'learning'} (home missing)", one.stdout)
        self.assertIn(f", {self.work / 'older' / 'wt'}", one.stdout)  # in no copy, so named
        self.assertNotIn("home missing", one.stderr)
        self.write_cfg(copy_sets={"learning": {"trees": [str(self.small)], "databases": []}})
        self.assertIn("program_set_named_twice", self.run_copy().stderr)
        self.write_cfg(copy_sets={"x": {"trees": [str(self.edu / "real")], "databases": []}})
        self.assertIn("forbidden_path_configured", self.run_copy().stderr)
        self.programs.write_text("[]", encoding="utf-8")
        self.write_cfg()
        bad = self.run_copy()
        self.assertEqual((bad.returncode, "programs_invalid" in bad.stderr), (2, True), bad.stderr)

    # spec: specs/ap/archive.md#R66
    def test_only_the_real_the_owner_named_is_copied_and_whole(self) -> None:
        task, other, word = self.work / "edu-task", self.work / "edu-other", "act-rq-" + "0a" * 16
        real = task / "real"
        for path in (task / "a.md", real / "rows.json", real / "w" / "real" / "deep.json", real / "big" / "b.json", task / "wt" / "real" / "no.json",
                     other / "a.md", other / "real" / "no.json"):
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text(path.name, encoding="utf-8")
        sets = {"tasks": {"trees": [str(task), str(other)], "databases": []}, "rows": {"trees": [str(real)], "databases": []},
                "rows-big": {"trees": [str(real / "big")], "databases": []}}
        self.write_cfg(copy_sets={k: sets[k] for k in ("rows", "tasks", "rows-big")}, real={str(real): word})
        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)  # the gaps of the fixture; no set failed
        self.assertEqual([line.split(":")[0] for line in res.stdout.splitlines() if ": sent " in line], ["tasks", "rows", "rows-big"])  # real last
        took = {f.name.split("-2")[0]: {"/" + n for n in self.decrypt_members(f)} for f in (self.remote / "fake" / "vps-private-copy-enc").iterdir()}
        self.assertEqual(took, {"tasks": {str(task / "a.md"), str(other / "a.md")}, "rows": {str(real / "rows.json"), str(real / "w" / "real" / "deep.json")},
                                "rows-big": {str(real / "big" / "b.json")}})
        said = next(line for line in res.stdout.splitlines() if line.startswith("private-copy: in no copy"))
        for named in (task, other): self.assertIn(f"{named} (below real/)", said)  # the real/ that nobody named stays out, and is said
        shutil.rmtree(task / "wt")
        said = next(line for line in self.run_copy(extra_args=("--set", "rows-big"), extra_env={"FAKE_REMOTE_ROOT": str(self.root / "second")}).stdout.splitlines() if line.startswith("private-copy: in no copy"))
        self.assertNotIn(f"{task} (below real/)", said)

        link = self.work / "edu-link" / "real"
        link.parent.mkdir(); link.symlink_to(real)
        linked = {**sets, "link": {"trees": [str(link)], "databases": []}}
        for case, trees, named, code in (
            ("no word", sets, {str(real): "he said so"}, "config_invalid"),
            ("a directory of another name", sets, {str(task): word}, "config_invalid"),
            ("named but copied whole by no set", {k: v for k, v in sets.items() if k != "rows"}, {str(real): word}, "config_invalid"),
            ("a link", linked, {str(real): word, str(link): word}, "config_invalid"),
            ("another real", {**sets, "x": {"trees": [str(other / "real")], "databases": []}}, {str(real): word}, "forbidden_path_configured"),
            ("nobody named it", sets, {}, "forbidden_path_configured"),
        ):
            with self.subTest(case=case):
                self.write_cfg(copy_sets=trees, real=named)
                bad = self.run_copy()
                self.assertEqual((bad.returncode, code in bad.stderr), (2, True), bad.stderr)

    # spec: specs/ap/archive.md#R66
    def test_a_real_below_a_copied_worktree_or_outside_work_is_named(self) -> None:
        task, state = self.work / "edu-task", self.root / "state"
        self.write_cfg(copy_sets={"tasks": {"trees": [str(task), str(state)], "databases": []}}, left_out={str(task / "real"): "not copied: asked"})
        for path in (task / "a.md", task / "real" / "rows.json", state / "a.md"):
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text("x", encoding="utf-8")
        said = lambda: next(line for line in self.run_copy(extra_args=("--set", "tasks")).stdout.splitlines() if line.startswith("private-copy: in no copy"))
        self.assertIn(str(task / "real"), said())
        self.assertNotIn("(below real/)", said())
        for path in (task / "wt" / "x" / "real" / "rows.json", state / "Real" / "rows.json"):
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text("x", encoding="utf-8")
        self.assertIn(f"{task} (below real/)", said())
        self.assertIn(f"{state} (below real/)", said())

    # spec: specs/ap/archive.md#R66
    def test_what_waits_for_a_word_stays_a_gap_while_it_is_worked_on(self) -> None:
        self.write_programs(host="open", academy="private", phone="private")
        self.write_cfg(left_out={str(self.work / "academy"): "waits for the owner: asked", str(self.work / "phone"): "waits for the owner: asked",
                                 str(self.work / "edu-named"): "waits for the owner: asked", str(self.work / "edu-answered"): "not copied: his word"})
        old = time.time() - 15 * 86400
        for rel, live in (("work/academy/a.md", True), ("work/phone/a.md", False), ("work/edu-answered/a.md", True), ("archive/academy-exam/a.md", True),
                          ("archive/phone-app/a.md", False), ("archive/edu-named/a.md", True)):
            path = self.root / rel
            path.parent.mkdir(parents=True); path.write_text(rel, encoding="utf-8")
            if not live: os.utime(path, (old, old))
        (self.work / "loose.md").write_text("in no copy", encoding="utf-8")
        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("gap 3 uncovered: <academy directory>, <academy directory>, <academy directory>\n", res.stderr)
        self.assertIn("private-copy: in no copy, 7 named: ", res.stdout)
        self.assertIn("1 files directly in " + str(self.work), res.stdout)

    # spec: specs/ap/archive.md#R66
    def test_what_the_open_copy_refuses_by_name_inside_a_home_is_a_gap_unless_copied(self) -> None:
        self.write_programs(host="open", studio="open")
        old = time.time() - 15 * 86400
        for rel in ("work/host/try/a/data/rows.csv", "work/host/try/a/run.sqlite", "work/host/wt/a.rs", "work/host/real/a.json",
                    "work/host/try/b.md", "work/studio/lesson-video/a.md", "work/studio/try/exports/b.md", "work/ws-old/data/a.csv"):
            path = self.root / rel
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text(rel, encoding="utf-8")
        stale = self.work / "host" / "evidence" / "a.txt"
        stale.parent.mkdir(); stale.write_text("old", encoding="utf-8"); os.utime(stale, (old, old))
        # When open-refused did not run, refused items inside open homes remain gaps as before.
        skipped = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertEqual(skipped.returncode, 1, skipped.stdout + skipped.stderr)
        self.assertIn(f"gap 2 uncovered: {self.work / 'host'} (2 refused by name inside: try/a/data; try/a/run.sqlite), "
                      f"{self.work / 'studio'} (2 refused by name inside)\n", skipped.stderr)
        shutil.rmtree(self.remote)
        # On a full run, open-refused copies them (including old ones) and clears those gaps.
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertRegex(res.stdout, r"open-refused: sent .* 5 of 5 files equal; 0 credential-like files left out")
        self.assertNotIn("lesson-video", res.stdout + res.stderr)
        self.assertNotIn("exports", res.stdout + res.stderr)
        for d in (self.work / "host", self.work / "studio", self.remote): shutil.rmtree(d)  # the remote: two runs in one second share a name
        rows = json.loads(self.programs.read_text(encoding="utf-8")); rows[0]["also"] = [str(self.work / "further")]
        self.programs.write_text(json.dumps(rows), encoding="utf-8")
        gone = self.run_copy()
        self.assertEqual(gone.returncode, 1, gone.stdout + gone.stderr)
        self.assertIn("gap 3 uncovered: " + ", ".join(f"{self.work / n} (home missing)" for n in ("host", "further", "studio")) + "\n", gone.stderr)

    # spec: specs/ap/archive.md#R66
    def test_a_path_inside_an_entry_of_work_or_the_archive_is_refused(self) -> None:
        inside = self.work / "host" / "try" / "data"
        inside.mkdir(parents=True); (inside / "rows.csv").write_text("x", encoding="utf-8")
        for path in (inside, self.archive / "ws-old" / "x", self.work, self.root):
            for why in ("waits for the owner: asked", "not copied: his word"):
                with self.subTest(path=path, why=why):
                    self.write_cfg(left_out={str(path): why})
                    res = self.run_copy()
                    self.assertEqual((res.returncode, res.stdout, res.stderr), (2, "", "private-copy: private_path_not_direct\n"))
        self.write_cfg(copy_sets={"x": {"trees": [str(inside)], "databases": []}})
        self.assertIn("private_path_not_direct", self.run_copy().stderr)

    # spec: specs/ap/archive.md#R66
    def test_a_tree_is_copied_without_what_is_named_inside_it(self) -> None:
        for rel in ("built/a.bin", "packed.pack", "asked/a.md", "pictures/a.png", "notes/built/a.md"):
            path = self.edu / rel
            path.parent.mkdir(parents=True, exist_ok=True); path.write_text(rel, encoding="utf-8")
        sets = {"edu-lessons": {"trees": [str(self.edu)], "databases": []}, "pictures": {"trees": [str(self.edu / "pictures")], "databases": []}}
        inside = {str(self.edu / "built"): "made again by a script", str(self.edu / "packed.pack"): "not copied: too big"}
        self.write_cfg(sets, {**inside, str(self.edu / "asked"): "waits for the owner: asked"})
        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn("gap 1 uncovered: ", res.stderr)
        self.assertIn(f"private-copy: in no copy, 2 named: {self.edu / 'packed.pack'}, {self.edu / 'asked'}\n", res.stdout)
        got = {name: {Path(m).relative_to(str(self.edu)[1:]).as_posix() for m in self.decrypt_member_names(next((self.remote / "fake" / "vps-private-copy-enc").glob(name + "-2*")))}
               for name in sets}
        self.assertEqual(got, {"edu-lessons": {self.secret_fname, "notes/built/a.md"}, "pictures": {"pictures/a.png"}})

    # spec: specs/ap/archive.md#R66
    def test_a_file_of_the_archive_that_is_left_out_is_named(self) -> None:
        (self.archive / "notes.md").write_text("x", encoding="utf-8")
        self.write_cfg(left_out={str(self.archive / "notes.md"): "not copied: his word"})
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn(f"private-copy: in no copy, 1 named: {self.archive / 'notes.md'}\n", res.stdout)

    # spec: specs/ap/archive.md#R66
    def test_unreadable_gap_directory_counts_as_gap(self) -> None:
        loader = importlib.machinery.SourceFileLoader("ap_private_copy", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        assert spec is not None
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        denied = self.tools / "denied-tool"
        denied.mkdir()
        sub = denied / "sub"
        sub.mkdir()
        real_walk = os.walk
        def walk_err(top, *a, onerror=None, **kw):
            for cur, ds, fs in real_walk(top, *a, onerror=onerror, **kw):
                if cur == str(denied) and onerror is not None:
                    onerror(PermissionError(errno.EACCES, "denied", str(sub)))
                yield cur, ds, fs
        with mock.patch("os.walk", side_effect=walk_err):
            gaps = mod.find_gaps(str(self.work), str(self.tools), {"edu-lessons": ([str(self.edu)], [])}, {})
        self.assertEqual(gaps, [str(denied)])

        stat_bad = self.tools / "lstat-bad"
        stat_bad.mkdir()
        f = stat_bad / "secret.txt"
        f.write_text("x", encoding="utf-8")
        real_lstat = os.lstat
        def fail_lstat(path, *a, **kw):
            if os.fspath(path) == str(f):
                raise PermissionError(errno.EACCES, "denied", str(f))
            return real_lstat(path, *a, **kw)
        with mock.patch("os.lstat", side_effect=fail_lstat):
            gaps = mod.find_gaps(str(self.work), str(self.tools), {"edu-lessons": ([str(self.edu)], [])}, {})
        self.assertEqual(gaps, [str(stat_bad)])

    # spec: specs/ap/archive.md#R66
    def test_lock_prevents_concurrent_run_and_symlink_refused(self) -> None:
        lock = self.root / "run.lock"
        with open(lock, "w", encoding="utf-8") as fh:
            fcntl.flock(fh.fileno(), fcntl.LOCK_EX | fcntl.LOCK_NB)
            busy = self.run_copy(lock_file=lock)
        self.assertEqual(busy.returncode, 4, busy.stderr)
        self.assertIn("private-copy: busy", busy.stderr)
        self.assertFalse((self.remote / "fake" / "vps-private-copy-enc").exists())

        link = self.root / "link.lock"
        link.symlink_to(self.root / "target.lock")
        bad = self.run_copy(lock_file=link)
        self.assertEqual(bad.returncode, 3, bad.stderr)
        self.assertIn("private-copy: lock_failed", bad.stderr)
        self.assertFalse((self.remote / "fake" / "vps-private-copy-enc").exists())

        ok = self.run_copy(lock_file=lock)
        self.assertEqual(ok.returncode, 0, ok.stderr)

    # spec: specs/ap/archive.md#R66
    def test_every_archive_ever_sent_stays_on_the_remote(self) -> None:
        folder = self.remote / "fake" / "vps-private-copy-enc"
        folder.mkdir(parents=True)
        for name in ("edu-lessons", "small"):
            for day in range(1, 31):
                (folder / f"{name}-202611{day:02d}T000000Z.tar.zst.gpg").write_bytes(b"old")
        (folder / "edu-lessons-manual-keep.tar.zst.gpg").write_bytes(b"keep")
        before = {p.name: p.read_bytes() for p in folder.iterdir()}

        bad = self.run_copy(extra_env={"FAKE_RCLONE_BAD_READBACK": "1"})
        self.assertEqual(bad.returncode, 3)
        self.assertIn("readback_mismatch", bad.stderr)
        for sent in {p.name for p in folder.iterdir()} - set(before): (folder / sent).unlink()  # else a run in the same second meets its name

        (self.edu / self.secret_fname).unlink()
        (self.edu / "other.txt").write_text("other", encoding="utf-8")
        ok = self.run_copy()
        self.assertEqual(ok.returncode, 0, ok.stderr)
        after = {p.name: p.read_bytes() for p in folder.iterdir()}
        self.assertEqual({n: after.get(n) for n in before}, before)
        self.assertEqual(sorted(n.rsplit("-", 1)[0] for n in after.keys() - before.keys()), ["edu-lessons", "small"])
        # No verb but these two reaches the remote, whatever the set, and an upload never writes over an object
        calls = [line.split() for line in self.rclone_log.read_text(encoding="utf-8").splitlines()]
        self.assertEqual({c[0] for c in calls}, {"copyto", "lsf"})
        self.assertTrue(all("--immutable" in c for c in calls if c[0] == "copyto" and c[-1].startswith("fake:")))
        # and no option brings the deletion back
        refused = self.run_copy(extra_args=("--keep", "14"))
        self.assertEqual((refused.returncode, "--keep" in refused.stderr), (2, True))

    # spec: specs/ap/archive.md#R66
    def test_missing_source_and_forbidden_paths_refused(self) -> None:
        self.write_cfg(copy_sets={"edu-lessons": {"trees": [str(self.root / "nope")], "databases": []}})
        res = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertNotEqual(res.returncode, 0)
        self.assertIn("edu-lessons: missing_source", res.stderr)

        for bad_path in ("/", "//", "/etc", "/var/lib", "/etc/line-gateway/env", "/var/lib/phoneagent", "/var/lib/phoneagent/data"):
            self.write_cfg(copy_sets={"edu-lessons": {"trees": [bad_path], "databases": []}})
            res = self.run_copy(extra_args=("--set", "edu-lessons"))
            self.assertEqual(res.returncode, 2)
            self.assertIn("forbidden_path_configured", res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_a_database_of_a_container_goes_as_a_dump_that_was_read_once(self) -> None:
        make_exe(self.bin_dir / "docker", FAKE_DOCKER)
        store, folder = self.root / "store", self.remote / "fake" / "vps-private-copy-enc"
        for d in ("files", "pg", "run"): (store / d).mkdir(parents=True)
        (store / "files" / "a").write_text("a", encoding="utf-8"); (store / "pg" / "live").write_text("live", encoding="utf-8")
        cfg = {"data": {"trees": [str(store)], "databases": ["postgres:box/usr/base"]}}
        self.write_cfg(copy_sets=cfg, left_out={str(store / "pg"): "not copied: dumped", str(store / "run"): "made again by it"})
        res = self.run_copy(extra_args=("--set", "data"))
        self.assertIn("data: sent ", res.stdout, res.stderr)
        self.assertEqual({k: v for k, v in self.decrypt_members(next(folder.iterdir())).items()}, {"db/base.pgdump": b"dump of usr base", str(store / "files" / "a")[1:]: b"a"})
        for fail in ("pg_dump", "pg_restore", "empty"):
            with self.subTest(fail=fail):
                bad = self.run_copy(extra_args=("--set", "data"), extra_env={"FAKE_DOCKER_FAIL": fail})
                self.assertEqual((bad.returncode, "data: db_backup_failed (0)" in bad.stderr, len(list(folder.iterdir()))), (3, True, 1), bad.stderr)
        for wrong in ("postgres:box/usr", "postgres:Box/usr/base", "postgres:box/usr/base;x", "postgres:-v/usr/base"):
            with self.subTest(wrong=wrong):
                self.write_cfg(copy_sets={"data": {"trees": [], "databases": [wrong]}})
                self.assertEqual(self.run_copy(extra_args=("--set", "data")).returncode, 2)

    # spec: specs/ap/archive.md#R66
    def test_credential_filter_in_git_dirs_symlinks_and_extensionless(self) -> None:
        git_dir = self.edu / ".git"
        git_dir.mkdir()
        (git_dir / "HEAD").write_text("ref: refs/heads/main\n", encoding="utf-8")
        (git_dir / "config").write_text('[remote "origin"]\n\turl = https://u:tok@example.invalid/r.git\n', encoding="utf-8")
        (git_dir / "credentials.json").write_text("{}", encoding="utf-8")
        (git_dir / "id_rsa").write_text("priv", encoding="utf-8")
        (git_dir / ".env").write_text("K=V\n", encoding="utf-8")
        (self.edu / "credentials").write_text("extless", encoding="utf-8")
        (self.edu / ".git-credentials").write_text("https://u:p@example.invalid\n", encoding="utf-8")
        ssh_dir = self.edu / ".ssh"
        ssh_dir.mkdir()
        (ssh_dir / "authorized_keys").write_text("ssh-ed25519 AAAA\n", encoding="utf-8")
        gnupg_dir = self.edu / ".gnupg"
        gnupg_dir.mkdir()
        (gnupg_dir / "trustdb.gpg").write_bytes(b"gpg")
        os.symlink("/should/not/be/recorded", self.edu / "secret-link.key")
        small_git = self.small / ".git"
        small_git.mkdir()
        (small_git / "config").write_text('[remote "origin"]\n\turl = https://github.com/org/repo.git\n', encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        # edu-lessons keeps secret_fname + .git/HEAD; leaves out existing credentials.json + 9 new credential items.
        self.assertIn("2 of 2 files equal; 10 credential-like files left out", res.stdout)
        self.assertIn("4 of 4 files equal; 0 credential-like files left out", res.stdout)
        folder = self.remote / "fake" / "vps-private-copy-enc"
        edu_enc = next(p for p in folder.iterdir() if p.name.startswith("edu-lessons-"))
        names = self.decrypt_member_names(edu_enc)
        self.assertTrue(any(n.endswith(".git/HEAD") for n in names))
        for bad in (".git/config", ".git/credentials.json", ".git/id_rsa", ".git/.env", ".git-credentials", "credentials", ".ssh/authorized_keys", ".gnupg/trustdb.gpg", "secret-link.key"):
            self.assertFalse(any(n.endswith(bad) for n in names), bad)
        small_enc = next(p for p in folder.iterdir() if p.name.startswith("small-"))
        self.assertTrue(any(n.endswith(".git/config") for n in self.decrypt_member_names(small_enc)))

    # spec: specs/ap/archive.md#R66
    def test_empty_sets_empty_dirs_and_zero_byte_db_refused_without_pruning(self) -> None:
        self.write_cfg(copy_sets={"edu-lessons": {"trees": [], "databases": []}})
        bad_cfg = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertEqual(bad_cfg.returncode, 2)
        self.assertIn("config_invalid", bad_cfg.stderr)

        folder = self.remote / "fake" / "vps-private-copy-enc"
        folder.mkdir(parents=True)
        for day in range(1, 15):
            (folder / f"edu-lessons-202611{day:02d}T000000Z.tar.zst.gpg").write_bytes(b"old")
            (folder / f"small-202611{day:02d}T000000Z.tar.zst.gpg").write_bytes(b"old")

        empty_dir = self.root / "empty-dir"
        empty_dir.mkdir()
        self.write_cfg(copy_sets={"edu-lessons": {"trees": [str(empty_dir)], "databases": []}})
        res_empty = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertNotEqual(res_empty.returncode, 0)
        self.assertIn("edu-lessons: empty_set", res_empty.stderr)
        self.assertTrue((folder / "edu-lessons-20261101T000000Z.tar.zst.gpg").exists())

        zero_db = self.root / "zero.sqlite"
        zero_db.write_bytes(b"")
        self.write_cfg(copy_sets={"small": {"trees": [str(self.small)], "databases": [str(zero_db)]}})
        res_db = self.run_copy(extra_args=("--set", "small"))
        self.assertNotEqual(res_db.returncode, 0)
        self.assertIn("small: db_empty (0)", res_db.stderr)
        self.assertTrue((folder / "small-20261101T000000Z.tar.zst.gpg").exists())
        self.assertNotIn("deletefile", self.rclone_log.read_text() if self.rclone_log.exists() else "")

    # spec: specs/ap/archive.md#R66
    def test_pipeline_error_and_signal_cleanup_and_import_error(self) -> None:
        loader = importlib.machinery.SourceFileLoader("ap_private_copy_err", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        assert spec is not None
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)

        # Missing ap-live-copy / RuntimeError during import yields CopyError.
        with mock.patch.object(importlib.machinery.SourceFileLoader, "exec_module", side_effect=RuntimeError("ap_pupil_store_spec")):
            with self.assertRaises(mod.CopyError) as cm:
                mod._load_live_copy()
        self.assertEqual(str(cm.exception), "live_copy_import_failed")

        # Pipeline launch failure (zstd OSError) kills gp and raises CopyError.
        ns = mock.Mock(recipient=str(self.pub), dest="fake:vps-private-copy-enc", secret="s", project="p", retry_wait=0)
        fake_env = {"PATH": f"{self.bin_dir}:{os.environ['PATH']}", "FAKE_REMOTE_ROOT": str(self.remote), "FAKE_PRIV_KEY": str(self.priv)}
        real_popen = subprocess.Popen
        real_run = subprocess.run

        fake_gp = mock.Mock(stdout=mock.Mock())
        fake_gp.poll.return_value = None
        def popen_zstd_fail(cmd, *a, **kw):
            if cmd[0] == "gpg" and "--decrypt" in cmd:
                return fake_gp
            if cmd[0] == "zstd" and "-dqc" in cmd:
                raise OSError(errno.ENOENT, "no zstd")
            return real_popen(cmd, *a, **kw)
        with mock.patch.dict(os.environ, fake_env), mock.patch.object(subprocess, "Popen", side_effect=popen_zstd_fail):
            with self.assertRaises(mod.CopyError) as cm:
                mod.copy_set("edu-lessons", [str(self.edu)], [], ns)
        self.assertIn("decrypt_or_unpack_failed", str(cm.exception))
        fake_gp.kill.assert_called_once()
        fake_gp.wait.assert_called_once()
        shutil.rmtree(self.remote, ignore_errors=True)

        # SIGTERM during pipeline tar kills and waits gp and zp.
        fake_gp2 = mock.Mock(stdout=mock.Mock())
        fake_gp2.poll.return_value = None
        fake_zp2 = mock.Mock(stdout=mock.Mock())
        fake_zp2.poll.return_value = None
        def popen_ok(cmd, *a, **kw):
            if cmd[0] == "gpg" and "--decrypt" in cmd: return fake_gp2
            if cmd[0] == "zstd" and "-dqc" in cmd: return fake_zp2
            return real_popen(cmd, *a, **kw)
        def run_sig(cmd, *a, **kw):
            if cmd[0] == "tar" and "-xf" in cmd:
                raise mod.CopyError("edu-lessons: interrupted (15)")
            return real_run(cmd, *a, **kw)
        with mock.patch.dict(os.environ, fake_env), mock.patch.object(subprocess, "Popen", side_effect=popen_ok), mock.patch.object(subprocess, "run", side_effect=run_sig):
            with self.assertRaises(mod.CopyError) as cm:
                mod.copy_set("edu-lessons", [str(self.edu)], [], ns)
        self.assertIn("interrupted (15)", str(cm.exception))
        fake_gp2.kill.assert_called_once(); fake_gp2.wait.assert_called_once()
        fake_zp2.kill.assert_called_once(); fake_zp2.wait.assert_called_once()
        shutil.rmtree(self.remote, ignore_errors=True)

        # rclone lsf raising OSError yields CopyError instead of uncaught traceback.
        def run_lsf_fail(cmd, *a, **kw):
            if cmd[:2] == ["rclone", "lsf"]:
                raise OSError(errno.ENOENT, "no rclone")
            return real_run(cmd, *a, **kw)
        with mock.patch.dict(os.environ, fake_env), mock.patch.object(subprocess, "run", side_effect=run_lsf_fail):
            with self.assertRaises(mod.CopyError) as cm:
                mod.copy_set("edu-lessons", [str(self.edu)], [], ns)
        self.assertIn("remote_list_failed", str(cm.exception))

    # spec: specs/ap/archive.md#R66
    def test_config_and_systemd_units(self) -> None:
        cfg = json.loads(CONFIG.read_text(encoding="utf-8"))
        self.assertEqual(set(cfg.keys()), {"copy", "left_out", "real"})
        # The directories named real that leave this host, each with the request that holds his word: one more is a change of this test
        four = ["/root/workspace/work/academy/real", "/root/workspace/archive/academy-edu-counsel-app-link/real",
                "/root/workspace/archive/academy-edu-item-cache-pgvector/real", "/root/workspace/private/academy-records/from-work/lifecycle-doubt-loop/real"]
        self.assertEqual(cfg["copy"]["academy-real"], {"trees": four, "databases": []})
        self.assertEqual(cfg["real"], dict.fromkeys(["/root/workspace/work/edu-lesson-marble/real", *four], "act-rq-de6a2580774d6c1230be2687096096fe"))
        self.assertEqual(cfg["copy"]["edu-lessons"], {"trees": ["/root/workspace/work/edu-lessons"], "databases": []})
        self.assertEqual(
            cfg["copy"]["small"],
            {
                "trees": [
                    "/var/lib/academy-gated-writes",
                    "/var/lib/academy-read/edu-ops/cards",
                    "/var/lib/gang-a/runner",
                    "/var/lib/gang-a/service",
                    "/var/lib/line-gateway/media",
                    "/root/workspace/tools/line-gateway/.git",
                    "/var/lib/learn-backend-arch",
                    "/var/lib/learn-tutor",
                    "/var/lib/agent-platform/private/pupil-terms",
                ],
                "databases": [
                    "/var/lib/academy-read/edu-ops/edu-ops-cache.sqlite",
                    "/var/lib/academy-read/edu-ops-print/print-queue.sqlite",
                    "/var/lib/line-gateway/queue.sqlite",
                ],
            },
        )
        self.assertEqual(cfg["copy"]["bundles-open"], {"trees": ["/root/workspace/archive/bundles/open"], "databases": []})
        self.assertEqual(cfg["copy"]["studio-commits"], {"trees": ["/root/workspace/platforms/studio/.git"], "databases": []})
        self.assertEqual(cfg["copy"]["bundles-asks"], {"trees": ["/root/workspace/archive/bundles/asks"], "databases": []})
        self.assertEqual(cfg["copy"]["studio-data"], {"trees": ["/var/lib/studio"], "databases": ["postgres:studio-pg/studio/studio"]})
        self.assertEqual(set(cfg["copy"]), {"edu-lessons", "small", "bundles-open", "bundles-asks", "studio-data", "studio-commits", "academy-tasks", "academy-papers", "academy-records", "academy-real",
                                            "lesson-marble", "lesson-marble-faces", "lesson-marble-looks",
                                            "lesson-real", "lesson-real-rehearsal", "lesson-real-install", "lesson-real-stores", "lesson-real-days"})
        # Every exemption word for word: one more, or one that no longer waits, is a change of this test
        work, archive, tools = "/root/workspace/work/", "/root/workspace/archive/", "/root/workspace/tools/"
        marble, checkout = work + "edu-lesson-marble/", "made again by checking out commit {} of academy-platform, on GitHub and in the bundle academy-platform-history"
        expected_left_out = {
            work + ".claude": "made again by Claude Code: only the lock of its scheduled jobs",
            marble + "wt": "not copied: worktrees, 1.2 GB; edits not committed there and commits not pushed are in no copy",
            marble + "interview/kit/.venv": "made again by installing the packages; 55 MB",
            marble + "tools/pc-browser.pack": "made again by tools/pc-browser.sh --pack; 99 MB",
            marble + "tools/private-db/parts": "made again by downloading rclone and pgvector; 58 MB",
            **{marble + d + "old-tree.pack": f"made again by git archive of commit {c} of academy-platform, on GitHub and in the bundle academy-platform-history; 54 MB"
               for d, c in (("trials-undo/", "5edd79a6"), ("trials-undo/r94/", "08477f70"))},
            **{marble + "trials-undo/r94/tree-" + c: checkout.format(c) for c in ("08477f70", "54b14b32", "ab1a59d6", "d5c9f956", "f1821e97")},
            **{archive + f"edu-lessons-backup-{at}.tgz": "not copied: its commits and files are in the set edu-lessons, but for one file of local settings"
               for at in ("20261128T215119Z", "20261128T220532Z")},
            archive + "bundles": "not copied: a file directly in it; its folders open/ and asks/ are the sets bundles-open and bundles-asks",
            "/var/lib/ontology-platform/academy": "not copied: ont-backup-academy.service sends this store every hour, encrypted, to vps-academy-backup-enc",
            "/var/lib/academy-read": "not copied: rendered pages, prints, locks and stores of November; its cards, its cache and the print queue are in the set small",
            "/var/lib/gang-a": "not copied: install/ (rehearsals and what an installation keeps to go back) and plans/; its runner/ and service/ are in the set small",
            "/var/lib/phoneagent": "not copied: ap-private-copy refuses this path; the state of the phone's broker lies on this host alone",
            "/var/lib/phoneworker": "not copied: the home of the worker's account, with the settings, logins and records of its CLIs",
            "/var/lib/line-gateway": "not copied: outbox/ and older backups; its media/ and queue.sqlite are in the set small",
            "/var/lib/studio/pg": "not copied: the files of the running database, whose dump is in the set studio-data",
            "/var/lib/studio/run": "made again by the container studio-pg: its socket",
            tools + "line-gateway": "made again by checking out its history (.git in the set small)",
            tools + "rea": "made again by downloading the tools",
            tools + "rea-android": "made again by downloading the tools",
        }
        self.assertEqual(cfg["left_out"], expected_left_out)
        self.cfg_path.write_text(json.dumps({"copy": {"edu-lessons": {"trees": [str(self.edu)], "databases": []}}, "made_again": {}}), encoding="utf-8")
        old_key = self.run_copy(extra_args=("--set", "edu-lessons"))
        self.assertEqual(old_key.returncode, 2)
        self.assertIn("config_invalid", old_key.stderr)
        svc = (DEPLOY / "ap-private-copy.service").read_text(encoding="utf-8")
        tmr = (DEPLOY / "ap-private-copy.timer").read_text(encoding="utf-8")
        for line in R52_LINES:
            self.assertEqual(svc.splitlines().count(line), 1, line)
        self.assertIn("Slice=night.slice", svc)
        self.assertIn("After=ap-live-copy.service", svc)
        self.assertIn("TemporaryFileSystem=/dev/shm:size=1500M,mode=0700", svc)
        self.assertIn("MemoryMax=2G", svc)
        self.assertNotIn("CPUQuota=", svc)
        self.assertNotIn("ONT_ROLE=", svc)
        self.assertIn("OnCalendar=*-*-* 18:40:00 UTC", tmr)

    # spec: specs/ap/archive.md#R66
    def test_set_too_large_refused_without_sending(self) -> None:
        loader = importlib.machinery.SourceFileLoader("ap_private_copy_size", str(SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        assert spec is not None
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        expected_bytes = (self.edu / self.secret_fname).stat().st_size
        ns = mock.Mock(recipient=str(self.pub), dest="fake:vps-private-copy-enc", secret="s", project="p", retry_wait=0)
        with mock.patch.object(mod, "MAX_SET_BYTES", 5):
            with self.assertRaises(mod.CopyError) as cm:
                mod.copy_set("edu-lessons", [str(self.edu)], [], ns)
        self.assertEqual(str(cm.exception), f"edu-lessons: set_too_large ({expected_bytes})")
        self.assertFalse((self.remote / "fake" / "vps-private-copy-enc").exists())

    # spec: specs/ap/archive.md#R66
    def test_left_out_wrong_reason_refused(self) -> None:
        for bad_reason in ("its history is copied", "made again by ", "not copied: ", "other: detail"):
            with self.subTest(reason=bad_reason):
                self.write_cfg(left_out={"/root/workspace/tools/x": bad_reason})
                res = self.run_copy(extra_args=("--set", "edu-lessons"))
                self.assertEqual(res.returncode, 2)
                self.assertIn("config_invalid", res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_recipient_read_from_backup_config(self) -> None:
        backup_cfg = self.root / "backup.json"
        backup_cfg.write_text(json.dumps({"recipient": str(self.pub)}), encoding="utf-8")
        env = {
            **os.environ,
            "PATH": f"{self.bin_dir}:{os.environ['PATH']}",
            "FAKE_REMOTE_ROOT": str(self.remote),
            "FAKE_RCLONE_LOG": str(self.rclone_log),
            "FAKE_PRIV_KEY": str(self.priv),
            "AP_BACKUP_CONFIG": str(backup_cfg),
        }
        base_cmd = [
            sys.executable, "-I", "-B", str(SCRIPT),
            "--config", str(self.cfg_path),
            "--dest", "fake:vps-private-copy-enc",
            "--work-root", str(self.work),
            "--archive-root", str(self.archive),
            "--tools-root", str(self.tools),
            "--programs", str(self.programs),
            "--lock-file", str(self.root / "rcpt.lock"),
            "--retry-wait", "0",
            "--set", "edu-lessons",
        ]
        ok = subprocess.run(base_cmd, env=env, capture_output=True, text=True, check=False)
        self.assertEqual(ok.returncode, 0, ok.stderr)
        self.assertIn("edu-lessons: sent ", ok.stdout)

        missing = subprocess.run(base_cmd, env={**env, "AP_BACKUP_CONFIG": str(self.root / "nope.json")}, capture_output=True, text=True, check=False)
        self.assertEqual(missing.returncode, 2)
        self.assertIn("backup_config_missing", missing.stderr)

    # spec: specs/ap/archive.md#R66
    def test_open_refused_copied_and_run_is_green(self) -> None:
        also_home = self.work / "lead"
        also_home.mkdir()
        self.programs.write_text(json.dumps([
            {"name": "host", "directory": str(self.work / "host"), "also": [str(also_home)], "intent": "host", "repositories": [], "data": "none", "copy": "open"},
        ]), encoding="utf-8")
        ref1 = self.work / "host" / "try" / "a" / "data" / "rows.csv"
        ref2 = self.work / "host" / "try" / "a" / "run.sqlite"
        ref3 = also_home / "evidence" / "note.txt"
        normal = self.work / "host" / "try" / "a" / "normal.md"
        for p, body in ((ref1, "csv-body"), (ref2, "sqlite-body"), (ref3, "also-home-body"), (normal, "not-refused")):
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(body, encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertEqual(res.stderr, "")
        self.assertIn("edu-lessons: sent ", res.stdout)
        self.assertIn("small: sent ", res.stdout)
        self.assertIn("open-refused: sent ", res.stdout)
        self.assertIn("3 of 3 files equal; 0 credential-like files left out", res.stdout)
        folder = self.remote / "fake" / "vps-private-copy-enc"
        enc = next(p for p in folder.iterdir() if p.name.startswith("open-refused-"))
        members = self.decrypt_members(enc)
        self.assertEqual(
            {"/" + k: v for k, v in members.items()},
            {str(ref1): b"csv-body", str(ref2): b"sqlite-body", str(ref3): b"also-home-body"},
        )

    # spec: specs/ap/archive.md#R66
    def test_open_refused_includes_60_day_old_file(self) -> None:
        old_file = self.work / "host" / "evidence" / "aged.txt"
        old_file.parent.mkdir(parents=True)
        old_file.write_text("sixty-days-old", encoding="utf-8")
        old_ts = time.time() - 60 * 86400
        os.utime(old_file, (old_ts, old_ts))

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)
        self.assertIn("open-refused: sent ", res.stdout)
        self.assertRegex(res.stdout, r"open-refused: sent .* 1 of 1 files equal; 0 credential-like files left out")
        folder = self.remote / "fake" / "vps-private-copy-enc"
        enc = next(p for p in folder.iterdir() if p.name.startswith("open-refused-"))
        self.assertEqual({"/" + k: v for k, v in self.decrypt_members(enc).items()}, {str(old_file): b"sixty-days-old"})

    # spec: specs/ap/archive.md#R66
    def test_open_refused_leaves_out_credential_like_file_and_stays_red(self) -> None:
        good = self.work / "host" / "data" / "rows.csv"
        cred_inside = self.work / "host" / "data" / "secret.key"
        cred_direct = self.work / "host" / "credentials.json"
        good.parent.mkdir(parents=True)
        good.write_text("rows", encoding="utf-8")
        cred_inside.write_text("private-key", encoding="utf-8")
        cred_direct.write_text('{"k":"v"}', encoding="utf-8")

        res = self.run_copy()
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertRegex(res.stdout, r"open-refused: sent .* 1 of 1 files equal; 2 credential-like files left out")
        folder = self.remote / "fake" / "vps-private-copy-enc"
        enc = next(p for p in folder.iterdir() if p.name.startswith("open-refused-"))
        self.assertEqual({"/" + k: v for k, v in self.decrypt_members(enc).items()}, {str(good): b"rows"})
        self.assertIn(f"gap 1 uncovered: {self.work / 'host'} (2 refused by name inside: data; credentials.json)\n", res.stderr)

        # Credential-like file alone: no open-refused set sent, run stays red and names it.
        shutil.rmtree(self.work / "host" / "data")
        shutil.rmtree(self.remote)
        only_cred = self.run_copy()
        self.assertEqual(only_cred.returncode, 1, only_cred.stdout + only_cred.stderr)
        self.assertNotIn("open-refused", only_cred.stdout + only_cred.stderr)
        self.assertIn(f"gap 1 uncovered: {self.work / 'host'} (1 refused by name inside: credentials.json)\n", only_cred.stderr)
        self.assertFalse(any(p.name.startswith("open-refused-") for p in (self.remote / "fake" / "vps-private-copy-enc").iterdir()))

    # spec: specs/ap/archive.md#R66
    def test_open_refused_skips_real_wt_build_dirs_and_links(self) -> None:
        host = self.work / "host"
        keep = host / "data" / "keep.csv"
        keep.parent.mkdir(parents=True)
        keep.write_text("keep-me", encoding="utf-8")

        outside_dir = self.root / "outside-dir"
        outside_dir.mkdir()
        (outside_dir / "linked.csv").write_text("do-not-follow", encoding="utf-8")
        outside_file = self.root / "outside.sqlite"
        outside_file.write_text("do-not-follow-file", encoding="utf-8")

        for rel in (
            "real/data/no1.csv", "data/real/no2.csv",
            "wt/data/no3.csv", "data/wt/no4.csv",
            ".git/data/no5.csv", "data/.git/HEAD",
            "node_modules/data/no6.csv", "data/target/no7.bin",
            "data/.venv/no8.txt", "data/__pycache__/no9.pyc",
        ):
            p = host / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(rel, encoding="utf-8")
        (host / "link-data").symlink_to(outside_dir)
        (host / "link-file.sqlite").symlink_to(outside_file)
        (host / "data" / "sub-link").symlink_to(outside_dir)
        (host / "data" / "file-link").symlink_to(outside_file)

        res = self.run_copy()
        self.assertRegex(res.stdout, r"open-refused: sent .* 2 of 2 files equal; 0 credential-like files left out")
        folder = self.remote / "fake" / "vps-private-copy-enc"
        enc = next(p for p in folder.iterdir() if p.name.startswith("open-refused-"))
        self.assertEqual({"/" + k: v for k, v in self.decrypt_members(enc).items()}, {str(keep): b"keep-me", str(host / "data/__pycache__/no9.pyc"): b"data/__pycache__/no9.pyc"})
        # What lies in real/ inside a refused directory is in no copy, so it keeps the alarm while it is young.
        self.assertEqual(res.returncode, 1, res.stdout + res.stderr)
        self.assertIn(f"gap 1 uncovered: {host} (1 refused by name inside: data)\n", res.stderr)
        old = time.time() - 15 * 86400
        os.utime(host / "data" / "real" / "no2.csv", (old, old)); shutil.rmtree(self.remote)
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stdout + res.stderr)

    # spec: specs/ap/archive.md#R66
    def test_open_refused_above_bound_refused_red_and_names_three_largest(self) -> None:
        data_dir = self.work / "host" / "data"
        data_dir.mkdir(parents=True)
        mb = 1024 * 1024
        files = [
            (data_dir / "largest-1.bin", 220 * mb),
            (data_dir / "largest-2.bin", 180 * mb),
            (data_dir / "largest-3.bin", 120 * mb),
            (data_dir / "smaller-4.bin", 10 * mb),
        ]
        for path, size in files:
            with open(path, "wb") as fh:
                fh.truncate(size)

        res = self.run_copy()
        self.assertEqual(res.returncode, 3, res.stdout + res.stderr)
        self.assertIn("edu-lessons: sent ", res.stdout)
        self.assertIn("small: sent ", res.stdout)
        self.assertNotIn("open-refused: sent ", res.stdout)
        too_large = next((line for line in res.stderr.splitlines() if "open-refused: set_too_large" in line), "")
        self.assertTrue(too_large, res.stderr)
        for path, _ in files[:3]:
            self.assertIn(str(path), too_large)
        self.assertNotIn(str(files[3][0]), too_large)
        folder = self.remote / "fake" / "vps-private-copy-enc"
        self.assertFalse(any(p.name.startswith("open-refused-") for p in folder.iterdir()))

    # spec: specs/ap/archive.md#R66
    def test_open_refused_set_failure_stays_red(self) -> None:
        ref = self.work / "host" / "data" / "rows.csv"
        ref.parent.mkdir(parents=True)
        ref.write_text("rows", encoding="utf-8")

        res = self.run_copy(extra_env={"FAKE_RCLONE_FAIL_SET": "open-refused"})
        self.assertEqual(res.returncode, 3, res.stdout + res.stderr)
        self.assertIn("edu-lessons: sent ", res.stdout)
        self.assertIn("small: sent ", res.stdout)
        self.assertNotIn("open-refused: sent ", res.stdout)
        self.assertIn("open-refused: upload_failed", res.stderr)
        self.assertIn(f"gap 1 uncovered: {self.work / 'host'} (1 refused by name inside: data)\n", res.stderr)
        folder = self.remote / "fake" / "vps-private-copy-enc"
        self.assertFalse(any(p.name.startswith("open-refused-") for p in folder.iterdir()))

    # spec: specs/ap/archive.md#R66
    def test_open_refused_other_data_program_prints_no_path_in_any_output(self) -> None:
        self.programs.write_text(json.dumps([
            {"name": "studio", "directory": str(self.work / "studio"), "also": [], "intent": "studio", "repositories": [], "data": "pupils", "copy": "open"},
            {"name": "ownerprog", "directory": str(self.work / "ownerprog"), "also": [], "intent": "ownerprog", "repositories": [], "data": "owner", "copy": "open"},
        ]), encoding="utf-8")
        p_pupil = self.work / "studio" / "lesson-video" / "pupil-clip-9811.bin"
        p_owner = self.work / "ownerprog" / "evidence" / "owner-note-9822.txt"
        for p, body in ((p_pupil, "pupil-data"), (p_owner, "owner-data")):
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(body, encoding="utf-8")
        secret_tokens = ("lesson-video", "pupil-clip-9811.bin", "evidence", "owner-note-9822.txt", "pupil-secret-9833.key", "giant-pupil-9844.bin")

        # 1. Normal copy: succeeds, no inner path in stdout or stderr.
        ok = self.run_copy()
        self.assertEqual(ok.returncode, 0, ok.stdout + ok.stderr)
        self.assertRegex(ok.stdout, r"open-refused: sent .* 2 of 2 files equal; 0 credential-like files left out")
        for tok in secret_tokens:
            self.assertNotIn(tok, ok.stdout + ok.stderr)

        # 2. Credential-like file stays a gap: count alone, no inner path anywhere.
        shutil.rmtree(self.remote)
        cred = self.work / "studio" / "lesson-video" / "pupil-secret-9833.key"
        cred.write_text("k", encoding="utf-8")
        red = self.run_copy()
        self.assertEqual(red.returncode, 1, red.stdout + red.stderr)
        self.assertIn(f"{self.work / 'studio'} (1 refused by name inside)\n", red.stderr)
        for tok in secret_tokens:
            self.assertNotIn(tok, red.stdout + red.stderr)

        # 3. Over the 500 MB bound: refused, no inner path in any output.
        cred.unlink()
        shutil.rmtree(self.remote)
        giant = self.work / "studio" / "lesson-video" / "giant-pupil-9844.bin"
        with open(giant, "wb") as fh:
            fh.truncate(510 * 1024 * 1024)
        big = self.run_copy()
        self.assertEqual(big.returncode, 3, big.stdout + big.stderr)
        self.assertIn("open-refused: set_too_large", big.stderr)
        for tok in secret_tokens:
            self.assertNotIn(tok, big.stdout + big.stderr)

    # spec: specs/ap/archive.md#R66
    def test_open_refused_absent_when_no_refused_file(self) -> None:
        (self.work / "host" / "normal.md").write_text("plain", encoding="utf-8")
        (self.work / "host" / "data").mkdir()  # empty refused directory

        res1 = self.run_copy()
        self.assertEqual(res1.returncode, 0, res1.stdout + res1.stderr)
        self.assertNotIn("open-refused", res1.stdout + res1.stderr)
        folder = self.remote / "fake" / "vps-private-copy-enc"
        self.assertFalse(any(p.name.startswith("open-refused-") for p in folder.iterdir()))

        # Adding a refused file creates the set; removing it leaves no set and no line again.
        shutil.rmtree(self.remote)
        item = self.work / "host" / "data" / "item.csv"
        item.write_text("x", encoding="utf-8")
        res2 = self.run_copy()
        self.assertEqual(res2.returncode, 0, res2.stdout + res2.stderr)
        self.assertIn("open-refused: sent ", res2.stdout)
        self.assertTrue(any(p.name.startswith("open-refused-") for p in folder.iterdir()))

        shutil.rmtree(self.remote)
        item.unlink()
        res3 = self.run_copy()
        self.assertEqual(res3.returncode, 0, res3.stdout + res3.stderr)
        self.assertNotIn("open-refused", res3.stdout + res3.stderr)
        self.assertFalse(any(p.name.startswith("open-refused-") for p in folder.iterdir()))


if __name__ == "__main__":
    unittest.main()
