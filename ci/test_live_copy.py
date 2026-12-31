"""Tests of scripts/ap-live-copy and deploy/ap-live-copy.{service,timer}."""
import errno, hashlib, importlib.machinery, importlib.util, json, os, re, resource, shutil, signal, socket, sqlite3, stat, struct, subprocess, tarfile, tempfile, threading, time, unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT, DEPLOY = REPO / "scripts" / "ap-live-copy", REPO / "deploy"
SUMMARY_RE = re.compile(r"live-copy: (ok|partial) \S+ files=(\d+) links=(\d+) equal=(\d+) changed=(\d+) skipped=(\d+) named=(\d+) unread=(\d+) cpu=([0-9.]+)s\n?")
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

def load_script():
    loader = importlib.machinery.SourceFileLoader("ap_live_copy", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod

def parse_summary(out: str, state: str = "ok") -> tuple[int, int, int, int, int, int]:
    lines = out.splitlines()
    last = lines[-1] if lines else ""
    m = SUMMARY_RE.fullmatch(last)
    assert m is not None, f"unexpected summary line: {out!r}"
    assert m.group(1) == state, f"expected {state}, got: {out!r}"
    g = [int(x) for x in m.groups()[1:8]]
    return (g[0], g[1], g[3], g[4], g[5], g[6])

def make_student_db(path: Path, name: str = "가상학생갑", slug: str = "synth-alpha-01", sid: str = "9001234") -> Path:
    con = sqlite3.connect(path)
    con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
    con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
    con.execute("INSERT INTO heads VALUES (?, ?, ?)", ("student", slug, json.dumps({"name": {"kind": "text", "value": name}, "slug": {"kind": "text", "value": slug}, "student_id": {"kind": "text", "value": sid}})))
    con.commit(); con.close()
    return path

def _pg_msg(tag: bytes, body: bytes) -> bytes:
    return tag + struct.pack("!i", len(body) + 4) + body

def _recv_exact(conn: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk: raise EOFError("closed")
        buf.extend(chunk)
    return bytes(buf)

class FakePgUnixServer:
    def __init__(self, sock_dir: Path, port: int, *, rows=(), error_code: str | None = None, cut_after_rows: int | None = None, on_query=None):
        self.sock_path = sock_dir / f".s.PGSQL.{port}"
        self.rows, self.error_code, self.cut_after_rows, self.on_query = list(rows), error_code, cut_after_rows, on_query
        self.queries: list[str] = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(str(self.sock_path)); self._srv.listen(4); self._srv.settimeout(0.1)
        self._thread = threading.Thread(target=self._serve, daemon=True)
    def __enter__(self): self._thread.start(); return self
    def __exit__(self, *_):
        self._stop.set(); self._thread.join(timeout=2.0); self._srv.close(); self.sock_path.unlink(missing_ok=True)
    def _serve(self):
        while not self._stop.is_set():
            try: conn, _ = self._srv.accept()
            except socket.timeout: continue
            except OSError: return
            with conn:
                conn.settimeout(2.0)
                try: self._handle(conn)
                except (OSError, EOFError, struct.error): pass
    def _handle(self, conn: socket.socket):
        (length,) = struct.unpack("!i", _recv_exact(conn, 4)); _recv_exact(conn, length - 4)
        conn.sendall(_pg_msg(b"R", struct.pack("!i", 0))); conn.sendall(_pg_msg(b"Z", b"I"))
        while True:
            tag = _recv_exact(conn, 1); (qlen,) = struct.unpack("!i", _recv_exact(conn, 4)); body = _recv_exact(conn, qlen - 4)
            if tag == b"X": return
            if tag == b"Q":
                sql = body.rstrip(b"\0").decode("utf-8", "replace"); self.queries.append(sql)
                if self.on_query is not None: self.on_query(sql)
                if self.error_code is not None:
                    conn.sendall(_pg_msg(b"E", b"SERROR\0C" + self.error_code.encode("ascii") + b"\0Msecret-must-not-leak\0\0"))
                    conn.sendall(_pg_msg(b"Z", b"I")); continue
                for idx, row in enumerate(self.rows):
                    if self.cut_after_rows is not None and idx >= self.cut_after_rows: return
                    payload = bytearray(struct.pack("!h", len(row)))
                    for val in row:
                        if val is None: payload.extend(struct.pack("!i", -1))
                        else: enc = val.encode("utf-8"); payload.extend(struct.pack("!i", len(enc))); payload.extend(enc)
                    conn.sendall(_pg_msg(b"D", bytes(payload)))
                if self.cut_after_rows is not None and len(self.rows) >= self.cut_after_rows: return
                conn.sendall(_pg_msg(b"C", b"SELECT 1\0")); conn.sendall(_pg_msg(b"Z", b"I"))

def make_pg_marker(sock_dir: Path, port: int = 5432, *, domains=None) -> bytes:
    return json.dumps({"backend": "postgresql", "socket_dir": str(sock_dir), "port": port, "database": "academy", "user": "academy_engine", "domains": [{"name": "academy_memory", "pg_schema": "academy_memory"}] if domains is None else domains}).encode("utf-8")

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
        self.work, self.archive, self.repos, self.state, self.archive_state, self.host_root, self.remote, self.bin_dir = (self.tmp / d for d in ("work", "archive", "repos", "state", "archive-state", "host-root", "remote", "bin"))
        for d in (self.work, self.archive, self.repos, self.state, self.archive_state, self.host_root, self.remote, self.bin_dir): d.mkdir()
        (self.bin_dir / "rclone").write_text(FAKE_RCLONE, encoding="utf-8"); (self.bin_dir / "rclone").chmod(0o755)
        self.cfg = self.tmp / "backup.json"; self.cfg.write_text(json.dumps({"remote": "gdrive-lifecycle:vps-store-backup-enc", "recipient": str(self.recipient)}), encoding="utf-8")
        self.default_db = make_student_db(self.tmp / "default-academy_memory.sqlite", name="가상기본학생", slug="synth-default-00", sid="99990001")

    def run_copy(self, extra=None, args=(), cwd=None, state=None, archive_state=None, host_root=None, academy_db=None, roster_dir=None):
        env = {**os.environ, "PATH": f"{self.bin_dir}:{os.environ['PATH']}", "FAKE_REMOTE_ROOT": str(self.remote), "AP_BACKUP_CONFIG": str(self.cfg), **(extra or {})}
        adb = str(self.default_db) if academy_db is None else str(academy_db)
        st = str(self.state) if state is None else str(state)
        ast = str(self.archive_state) if archive_state is None else str(archive_state)
        hroot = str(self.host_root) if host_root is None else str(host_root)
        rdir = str(self.tmp / "absent-roster") if roster_dir is None else str(roster_dir)
        return subprocess.run(["python3", "-I", "-B", str(SCRIPT), "--work", str(self.work), "--archive", str(self.archive), "--repos", str(self.repos), "--state", st, "--archive-state", ast, "--host-root", hroot, "--academy-db", adb, "--roster-dir", rdir, *args], capture_output=True, text=True, env=env, cwd=cwd)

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
            "real": ("ws-task-a/real/rows.json", "ws-task-a/try/x/Real/deep/rows.json"),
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
        old = self.archive / "edu-finished" / "roster.json"; old.parent.mkdir()
        old.write_text(json.dumps({"studentName": "가상학생정"}), encoding="utf-8")
        self.write_work("ws-task-a/note-by-finished.md", "a name that only a finished work knows: 가상학생정\n")
        self.write_work("ws-task-a/note-by-escaped.json", json.dumps({"note": "draft for 가상학생갑"}) + "\n")
        self.write_work("ws-task-a/가상학생갑-memo.md", "plain body\n")
        self.write_work("ws-task-a/note-by-boundary.txt", ("a" * 65532) + "가상학생갑\n")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("skipped=9", res.stdout)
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

    # spec: specs/ap/archive.md#R67
    def test_student_json_drops_only_type_words(self) -> None:
        mod = load_script()
        type_words = ("string", "number", "integer", "boolean", "object", "array", "null", "undefined", "any", "unknown")
        # Separate JSON files: lowercase "string", titlecase "String", real Korean name, real romanised name, and both in one JSON.
        self.write_work("edu-schema/lower.json", json.dumps({"studentName": "string"}) + "\n")
        self.write_work("edu-schema/title.json", json.dumps({"studentName": "String"}) + "\n")
        self.write_work("edu-schema/other-types.json", json.dumps({"items": [{"studentName": w} for w in type_words[1:]]}) + "\n")
        self.write_work("edu-schema/mixed-types.json", json.dumps({"items": [{"student_name": w.title()} for w in type_words]}) + "\n")
        self.write_work("edu-schema/korean.json", json.dumps({"studentName": "홍가명"}) + "\n")
        self.write_work("edu-schema/roman.json", json.dumps({"studentName": "Stringer Example"}) + "\n")
        self.write_work("edu-schema/both.json", json.dumps({"schema": {"studentName": "string"}, "row": {"studentName": "홍가명"}}) + "\n")
        self.write_work("ws-task-a/has-string.txt", "type is string\n")
        self.write_work("ws-task-a/has-other-types.txt", "number integer boolean object array null undefined any unknown\n")
        self.write_work("ws-task-a/has-korean.txt", "note for 홍가명\n")
        self.write_work("ws-task-a/has-roman.txt", "note for Stringer Example\n")

        # Sub-case 1: only "string" in JSON -> file with "string" is copied.
        only_lower = self.tmp / "only-lower"
        (only_lower / "edu-s").mkdir(parents=True)
        (only_lower / "edu-s" / "s.json").write_text(json.dumps({"studentName": "string"}), encoding="utf-8")
        terms_lower = mod.load_student_terms(self.default_db, only_lower, self.tmp / "absent-roster")
        self.assertFalse(mod.has_term(b"type is string\n", terms_lower))

        # Sub-case 2: only "String" in JSON -> file with "string" is copied.
        only_title = self.tmp / "only-title"
        (only_title / "edu-s").mkdir(parents=True)
        (only_title / "edu-s" / "s.json").write_text(json.dumps({"studentName": "String"}), encoding="utf-8")
        terms_title = mod.load_student_terms(self.default_db, only_title, self.tmp / "absent-roster")
        self.assertFalse(mod.has_term(b"type is string\n", terms_title))

        # Sub-case 3: both "string" and a real name in one JSON -> only the real one counts.
        both_dir = self.tmp / "both"
        (both_dir / "edu-s").mkdir(parents=True)
        (both_dir / "edu-s" / "both.json").write_text(json.dumps({"schema": {"studentName": "string"}, "row": {"studentName": "홍가명"}}), encoding="utf-8")
        terms_both = mod.load_student_terms(self.default_db, both_dir, self.tmp / "absent-roster")
        self.assertFalse(mod.has_term(b"type is string\n", terms_both))
        self.assertTrue(mod.has_term("note for 홍가명\n".encode("utf-8"), terms_both))

        # Sub-case 4: end-to-end archive over self.work checks all cases together.
        # Note: a romanised name like "Kim Example" also stays a name.
        self.write_work("edu-schema/kim.json", json.dumps({"studentName": "Kim Example"}) + "\n")
        self.write_work("ws-task-a/has-kim.txt", "note for Kim Example\n")
        terms = mod.load_student_terms(self.default_db, self.work, self.tmp / "absent-roster")
        for w in type_words:
            self.assertFalse(mod.has_term(f" {w} ".encode("utf-8"), terms), w)
        tar_path = self.tmp / "type-words.tar.gz"
        _, _, _, _, skipped, _, _ = mod.build_archive(self.work, self.repos, tar_path, self.tmp, terms=terms)
        self.assertEqual(skipped, 3)
        with tarfile.open(tar_path, "r:gz") as tf:
            names = set(tf.getnames())
        self.assertIn("work/ws-task-a/has-string.txt", names)
        self.assertIn("work/ws-task-a/has-other-types.txt", names)
        self.assertNotIn("work/ws-task-a/has-korean.txt", names)
        self.assertNotIn("work/ws-task-a/has-roman.txt", names)
        self.assertNotIn("work/ws-task-a/has-kim.txt", names)

        # Sub-case 5: roster files stay unchanged (not filtered by type words).
        rdir = self.tmp / "roster-dir"
        rdir.mkdir()
        (rdir / "roster-synth.json").write_text(json.dumps([{"student_name": "string"}]), encoding="utf-8")
        terms_roster = mod.load_student_terms(self.default_db, self.tmp / "empty-work", rdir)
        self.assertTrue(mod.has_term(b"type is string\n", terms_roster))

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
        self.assertFalse(any(l.startswith("Environment=ONT_ROLE=") for l in svc)); self.assertIn("TimeoutStartSec=10800", svc); self.assertIn("ProtectSystem=full", svc); self.assertTrue(any(l.startswith("OnCalendar=*-*-* ") for l in tmr))

    def test_dedup_hardlinks_empty_snapshot_and_gzip_level_6(self) -> None:
        body = "same-payload-bytes\n" * 40
        a_same = self.write_work("ws-dir-a/same.txt", body)
        b_same = self.write_work("ws-dir-b/same.txt", body)
        os.chmod(a_same, 0o644); os.utime(a_same, (1700000100, 1700000100))
        os.chmod(b_same, 0o600); os.utime(b_same, (1700000200, 1700000200))
        b_exec = self.write_work("ws-dir-b/same.sh", body)
        os.chmod(b_exec, 0o755)
        b_diff = self.write_work("ws-dir-b/diff.txt", body[:-1] + "X")
        self.write_work("ws-dir-a/empty.txt", "")
        self.write_work("ws-dir-b/empty.txt", "")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (5, 1, 0, 0, 0, 0))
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
        exe = members["work/ws-dir-b/same.sh"]
        self.assertEqual(exe.type, tarfile.REGTYPE)
        self.assertEqual(exe.mode & 0o111, 0o111)
        self.assertEqual(members["work/ws-dir-b/diff.txt"].type, tarfile.REGTYPE)
        for emp in ("work/ws-dir-a/empty.txt", "work/ws-dir-b/empty.txt"):
            self.assertEqual(members[emp].type, tarfile.REGTYPE)
            self.assertEqual(members[emp].size, 0)
        out = self.tmp / "dedup-out"; out.mkdir(mode=0o700)
        with tarfile.open(plain, "r:gz") as tf: tf.extractall(out, filter="data")
        self.assertEqual(sha256(out / "work/ws-dir-a/same.txt"), sha256(a_same))
        self.assertEqual(sha256(out / "work/ws-dir-b/same.txt"), sha256(b_same))
        self.assertEqual(sha256(out / "work/ws-dir-b/same.sh"), sha256(b_exec))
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
                call_n += 1; return MutatedReader(b"changed-during-read\n")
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

    def test_lc_and_learn_prefixes_keep_domain_exclusions(self) -> None:
        keep = ("lc-cost-zero/plan.md", "learn-linux/notes.md")
        drop = (
            "lc-edu-bad/a.md", "learn-student-notes/b.md", "lc-academy-x/c.md",
            "learn-phone-x/d.md", "lc-cost-zero/edu-sub/e.md", "learn-linux/private/f.md",
            "lc-cost-zero/wt/g.rs", "learn-linux/api.key",
        )
        for rel in (*keep, *drop): self.write_work(rel, f"body:{rel}\n")
        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, set(keep))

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

    def test_crash_replay_from_restore_txt(self) -> None:
        shared = "shared-synth-payload\n" * 20
        self.write_work("ws-alpha/shared.txt", shared)
        orig_dir = self.work / "ws-beta"
        self.write_work("ws-beta/shared.txt", shared)
        self.write_work("ws-beta/sub/plan.txt", "beta-plan\n")
        exec_file = self.write_work("ws-beta/run.sh", "#!/bin/sh\necho synth\n")
        os.chmod(exec_file, 0o755)

        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        wt = self.tmp / "wt-invented"
        git(repo, "worktree", "add", "-b", "synth-topic", str(wt))
        (wt / "committed.txt").write_text("unpushed-commit-body\n", encoding="utf-8")
        git(wt, "add", "committed.txt"); git(wt, "commit", "-m", "unpushed synth")
        wt_head = git(wt, "rev-parse", "HEAD")
        git(wt, "push", "-u", "origin", "synth-topic")
        other = self.tmp / "other-clone"
        git(self.tmp, "clone", str(bare), str(other))
        git(other, "push", "origin", "--delete", "synth-topic")
        # Also leave uncommitted edit and a stash to confirm neither is archived.
        (wt / "dirty.txt").write_text("not-saved\n", encoding="utf-8")
        (repo / "a.txt").write_text("stashed-line\n", encoding="utf-8")
        git(repo, "stash", "push", "-m", "synth stash")

        res = self.run_copy()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (3, 1, 0, 0, 0, 0))
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        crash = self.tmp / "crash"; crash.mkdir(mode=0o700)
        plain = crash / "archive.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        m = re.fullmatch(r"live-copy-[0-9]{8}T[0-9]{6}Z-([0-9a-f]{12})\.tar\.gz\.gpg", enc.name)
        self.assertIsNotNone(m); self.assertTrue(sha256(plain).startswith(m.group(1)))

        with tarfile.open(plain, "r:gz") as tf:
            members = tf.getmembers()
            first = members[0]
            self.assertEqual((first.name, first.type, first.mode), ("RESTORE.txt", tarfile.REGTYPE, 0o600))
            for ti in members:
                self.assertEqual((ti.uid, ti.gid, ti.uname, ti.gname), (0, 0, "", ""), ti.name)
                self.assertFalse(ti.name.startswith("changes/"), ti.name)
            restore_txt = tf.extractfile(first).read().decode("utf-8")

        for needed in ("uncommitted changes", "stashes", "ignored files", "commit on its branch"):
            self.assertIn(needed, restore_txt.lower())
        for forbidden in ("gdrive", "rclone", "park-kyungchan", "vps-live-copy-enc", "vps-store-backup-enc", "refs/stash", "changes/", "BASE.txt"):
            self.assertNotIn(forbidden, restore_txt)
        main_txt, eq_txt = restore_txt.split("\n4. ", 1)
        cmds = [ln.strip() for ln in main_txt.splitlines() if re.match(r"^\s+(tar|cp|git)\s+", ln)]
        self.assertEqual([c.split()[0] for c in cmds], ["tar", "cp", "git", "git", "git", "git", "git"])
        self.assertIn("mkdir -p", eq_txt)
        self.assertIn('git -C "<clones>/$repo" cat-file blob "$id"', eq_txt)
        self.assertIn('chmod "$mode"', eq_txt)
        self.assertIn("chmod", main_txt)
        self.assertIn("mkdir", main_txt)

        extract, dest, clone = crash / "extract", crash / "restored-ws-beta", crash / "restored-wt"
        extract.mkdir(mode=0o700)
        base_map = {
            "<archive>": str(plain), "<extract>": str(extract), "<dir>": "ws-beta", "<dest>": str(dest),
            "<repo-url>": str(bare), "<clone>": str(clone),
            "<bundle>": str(extract / "bundles" / "lifecycle-platform.bundle"),
            "<ref>": "refs/backup/refs/heads/synth-topic",
        }
        for raw in cmds:
            cmd = raw
            for k, v in base_map.items(): cmd = cmd.replace(k, v)
            subprocess.run(["bash", "-c", cmd], check=True, cwd=crash, capture_output=True, text=True)

        snap = lambda root: {str(p.relative_to(root)): (p.read_bytes(), bool(p.stat().st_mode & stat.S_IXUSR)) for p in sorted(root.rglob("*")) if p.is_file()}
        self.assertEqual(snap(dest), snap(orig_dir))
        self.assertEqual((dest / "shared.txt").stat().st_nlink, 1)
        self.assertEqual(git(clone, "rev-parse", "HEAD"), wt_head)
        self.assertEqual((clone / "committed.txt").read_text(encoding="utf-8"), "unpushed-commit-body\n")
        self.assertFalse((clone / "dirty.txt").exists())
        self.assertNotEqual(subprocess.run(["git", "-C", str(clone), "show-ref", "--verify", "refs/backup/refs/stash"], capture_output=True).returncode, 0)

        readme = (DEPLOY / "README.md").read_text(encoding="utf-8")
        sec = readme.split("## Restore from the live copy", 1)[1].split("\n## ", 1)[0]
        self.assertIn("RESTORE.txt", sec)
        self.assertIn("exits 4", sec)
        self.assertNotIn("changes/", readme)
        self.assertNotIn("BASE.txt", readme)
        self.assertNotIn("worktrees=", readme)

    def test_open_and_read_errors_count_as_unread(self) -> None:
        live_open = self.write_work("ws-task-a/open-err.txt", "open\n")
        live_read = self.write_work("ws-task-a/read-err.txt", "read\n")
        live_gone = self.write_work("ws-task-a/gone-err.txt", "gone\n")
        mod = load_script()
        tar_path = self.tmp / "io-err.tar.gz"
        real_open, real_fdopen = os.open, os.fdopen
        def fail_open(path, flags, *a, **kw):
            p = os.fsdecode(path)
            if p == str(live_open): raise PermissionError(errno.EACCES, "denied")
            if p == str(live_gone): raise FileNotFoundError(errno.ENOENT, "gone")
            return real_open(path, flags, *a, **kw)
        class FailRead:
            def __init__(self, real_fh): self._fh = real_fh
            def __enter__(self): return self
            def __exit__(self, *a): return self._fh.__exit__(*a)
            def fileno(self): return self._fh.fileno()
            def read(self, n=-1): raise OSError(errno.EIO, "io error")
        def fail_fdopen(fd, mode="r", *a, **kw):
            fh = real_fdopen(fd, mode, *a, **kw)
            return FailRead(fh) if os.path.samefile(fh.fileno(), live_read) else fh
        with mock.patch("os.open", side_effect=fail_open), mock.patch("os.fdopen", side_effect=fail_fdopen):
            _, files, _, _, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertEqual((files, unread), (0, 2))

    def test_unreadable_repo_counts_as_unread_and_exits_4(self) -> None:
        self.write_work("ws-task-a/keep.txt", "still-copied\n")
        for failing_cmd in ("rev-list", "bundle"):
            with self.subTest(failing_cmd=failing_cmd):
                shutil.rmtree(self.repos); self.repos.mkdir()
                shutil.rmtree(self.tmp / "origin-lifecycle-platform.git", ignore_errors=True)
                self.make_repo("lifecycle-platform", True)
                mod = load_script()
                tar_path = self.tmp / f"fail-{failing_cmd}.tar.gz"
                real_run_git = mod.run_git
                def hook_run_git(cwd, args, *a, **kw):
                    if failing_cmd == "rev-list" and args and args[0] == "rev-list": return 128, b""
                    if failing_cmd == "bundle" and args[:2] == ["bundle", "create"]: return 128, b""
                    return real_run_git(cwd, args, *a, **kw)
                with mock.patch.object(mod, "run_git", side_effect=hook_run_git):
                    _, files, _, _, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
                self.assertEqual((files, unread), (1, 1))
                with tarfile.open(tar_path, "r:gz") as tf:
                    self.assertNotIn("bundles/lifecycle-platform.bundle", tf.getnames())
                    self.assertIn("work/ws-task-a/keep.txt", tf.getnames())
        shutil.rmtree(self.repos); self.repos.mkdir()
        broken = self.repos / "lifecycle-platform"; (broken / ".git").mkdir(parents=True)
        res = self.run_copy()
        self.assertEqual(res.returncode, 4, res.stderr)
        self.assertEqual(parse_summary(res.stdout, state="partial"), (1, 0, 0, 0, 0, 1))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        self.assertEqual((out / "work" / "ws-task-a" / "keep.txt").read_text(encoding="utf-8"), "still-copied\n")

    def test_unix_socket_counts_as_named_not_unread(self) -> None:
        self.write_work("ws-task-a/keep.txt", "ok\n")
        sock_path = self.work / "ws-task-a" / "live.sock"
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        old_cwd = os.getcwd()
        try:
            os.chdir(sock_path.parent)
            try: s.bind(sock_path.name)
            finally: os.chdir(old_cwd)
            res = self.run_copy()
        finally:
            s.close()
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (1, 0, 0, 0, 1, 0))

    def test_walk_onerror_counts_unreadable_dir_as_unread(self) -> None:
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

    def test_file_changed_during_both_reads_truncated_filtered_and_listed(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        grow = self.write_work("ws-task-a/grow.log", "0123456789")
        shorter = self.write_work("ws-task-a/shorter.log", "abcde")
        clean_twin = self.write_work("ws-task-a/00-twin.txt", "0123456789")
        term_after = self.write_work("ws-task-a/term-after.log", "cleanbytes")
        term_inside = self.write_work("ws-task-a/term-inside.log", "가상학생갑rest")
        mod = load_script()
        terms = mod.load_student_terms(db, self.work)

        # First confirm CHANGED.txt is absent when nothing changed.
        clean_tar = self.tmp / "clean.tar.gz"
        mod.build_archive(self.work, self.repos, clean_tar, self.tmp)
        with tarfile.open(clean_tar, "r:gz") as tf:
            self.assertNotIn("CHANGED.txt", tf.getnames())

        payloads = {
            str(grow): (b"0123456789", b"0123456789EXTRA"),
            str(shorter): (b"abcde", b"ab"),
            str(term_after): (b"cleanbytes", "cleanbytes가상학생갑".encode("utf-8")),
            str(term_inside): (b"head", "가상학생갑tail".encode("utf-8")),
        }
        initial_sizes = {
            str(grow): 10,
            str(shorter): 5,
            str(term_after): 10,
            str(term_inside): len("가상학생갑".encode("utf-8")),
        }
        real_fstat, real_fdopen = os.fstat, os.fdopen
        calls: dict[str, int] = {}

        class FakeReader:
            def __init__(self, real_fh, data: bytes):
                self._fh, self._data, self._pos = real_fh, data, 0
            def __enter__(self): return self
            def __exit__(self, *a): return self._fh.__exit__(*a)
            def fileno(self): return self._fh.fileno()
            def read(self, n: int = -1) -> bytes:
                out = self._data[self._pos:] if n < 0 else self._data[self._pos:self._pos + n]
                self._pos += len(out)
                return out

        def fake_fdopen(fd, mode="r", *a, **kw):
            fh = real_fdopen(fd, mode, *a, **kw)
            for p, reads in payloads.items():
                if os.path.samefile(fh.fileno(), p):
                    idx = calls.get(p, 0)
                    calls[p] = idx + 1
                    return FakeReader(fh, reads[min(idx, 1)])
            return fh

        fstat_n: dict[str, int] = {}
        def fake_fstat(fd):
            st = real_fstat(fd)
            for p, sz in initial_sizes.items():
                if os.path.samefile(fd, p):
                    n = fstat_n.get(p, 0)
                    fstat_n[p] = n + 1
                    reported_size = sz if n % 2 == 0 else len(payloads[p][min(n // 2, 1)])
                    reported_mtime = st.st_mtime + (1 if n % 2 == 1 else 0)
                    reported_mtime_ns = st.st_mtime_ns + (1_000_000_000 if n % 2 == 1 else 0)
                    return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, st.st_uid, st.st_gid, reported_size, st.st_atime, reported_mtime, st.st_ctime), {"st_mtime_ns": reported_mtime_ns})
            return st

        tar_path = self.tmp / "changed.tar.gz"
        with mock.patch("os.fdopen", side_effect=fake_fdopen), mock.patch("os.fstat", side_effect=fake_fstat):
            res = mod.build_archive(self.work, self.repos, tar_path, self.tmp, terms)
        self.assertEqual(len(res), 7, f"expected 7-tuple with changed count, got {res!r}")
        _, files, links, changed, skipped, named, unread = res
        self.assertEqual((files, links, changed, skipped, named, unread), (1, 0, 3, 1, 0, 0))
        with tarfile.open(tar_path, "r:gz") as tf:
            names = tf.getnames()
            self.assertEqual(names[-1], "CHANGED.txt")
            changed_txt = tf.extractfile("CHANGED.txt").read().decode("utf-8").splitlines()
            self.assertEqual(changed_txt, [
                "work/ws-task-a/grow.log",
                "work/ws-task-a/shorter.log",
                "work/ws-task-a/term-after.log",
            ])
            # grow.log truncated to st_size matches clean_twin digest -> hard link.
            grow_ti = tf.getmember("work/ws-task-a/grow.log")
            self.assertEqual((grow_ti.type, grow_ti.linkname), (tarfile.LNKTYPE, "work/ws-task-a/00-twin.txt"))
            self.assertEqual(tf.extractfile("work/ws-task-a/shorter.log").read(), b"ab")
            self.assertEqual(tf.extractfile("work/ws-task-a/term-after.log").read(), b"cleanbytes")
            self.assertNotIn("work/ws-task-a/term-inside.log", names)
            restore_txt = tf.extractfile("RESTORE.txt").read().decode("utf-8")
            self.assertIn("CHANGED.txt", restore_txt)
            self.assertIn("mix two states", restore_txt)

    def test_worktree_unresolvable_head_unread_and_unborn_ok(self) -> None:
        self.make_repo("lifecycle-platform", True)
        repo = self.repos / "lifecycle-platform"
        unborn = self.tmp / "wt-unborn"
        git(repo, "worktree", "add", "--orphan", "-b", "unborn-synth", str(unborn))
        res_ok = self.run_copy()
        self.assertEqual(res_ok.returncode, 0, res_ok.stderr)
        self.assertIn("unread=0", res_ok.stdout)

        broken_wt = self.tmp / "wt-broken"
        git(repo, "worktree", "add", "--detach", str(broken_wt))
        (repo / ".git" / "worktrees" / "wt-broken" / "HEAD").write_text("not-a-valid-ref\n", encoding="utf-8")
        res_bad = self.run_copy()
        self.assertEqual(res_bad.returncode, 4, res_bad.stderr)
        self.assertIn("partial", res_bad.stdout)
        self.assertIn("unread=1", res_bad.stdout)
        out = self.restore(sorted((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())[-1])
        self.assertTrue((out / "bundles" / "lifecycle-platform.bundle").is_file())

    def test_missing_extra_repo_or_without_git_counts_as_unread(self) -> None:
        self.write_work("ws-task-a/keep.txt", "ok\n")
        missing = self.tmp / "missing-corpus"
        res_missing = self.run_copy(args=("--extra-repo", f"lifecycle-corpus={missing}"))
        self.assertEqual(res_missing.returncode, 4, res_missing.stderr)
        self.assertIn("partial", res_missing.stdout)
        self.assertIn("unread=1", res_missing.stdout)

        nogit = self.tmp / "nogit-corpus"; nogit.mkdir()
        res_nogit = self.run_copy(args=("--extra-repo", f"lifecycle-corpus={nogit}"))
        self.assertEqual(res_nogit.returncode, 4, res_nogit.stderr)
        self.assertIn("partial", res_nogit.stdout)
        self.assertIn("unread=1", res_nogit.stdout)

    def test_unreadable_top_work_dir_counts_as_unread(self) -> None:
        self.write_work("ws-good/keep.txt", "ok\n")
        denied = self.work / "ws-denied"; denied.mkdir()
        vanished = self.work / "ws-vanished"; vanished.mkdir()
        notdir = self.work / "ws-notdir"; notdir.mkdir()
        mod = load_script()
        real_scandir = os.scandir

        class FakeEntry:
            def __init__(self, real): self._real = real; self.name = real.name; self.path = real.path
            def is_symlink(self, follow_symlinks=False): return self._real.is_symlink()
            def is_dir(self, follow_symlinks=True):
                if self.name == "ws-denied": raise PermissionError(errno.EACCES, "denied", self.path)
                if self.name == "ws-vanished": raise FileNotFoundError(errno.ENOENT, "gone", self.path)
                if self.name == "ws-notdir": raise NotADirectoryError(errno.ENOTDIR, "not a dir", self.path)
                return self._real.is_dir(follow_symlinks=follow_symlinks)

        def patched_scandir(path="."):
            it = real_scandir(path)
            if os.fsdecode(path) == str(self.work):
                return [FakeEntry(e) for e in it]
            return it

        tar_path = self.tmp / "top-err.tar.gz"
        with mock.patch("os.scandir", side_effect=patched_scandir):
            res = mod.build_archive(self.work, self.repos, tar_path, self.tmp)
        self.assertEqual((res[1], res[-1]), (1, 1))

    def test_equal_blobs_listed_not_stored_and_restored_from_restore_txt(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        bare, _, _ = self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        pushed_bytes = b"hello origin blob\n" * 10
        term_bytes = "body with 가상학생갑 inside\n".encode("utf-8")
        (repo / "pushed.txt").write_bytes(pushed_bytes)
        (repo / "term_pushed.txt").write_bytes(term_bytes)
        git(repo, "add", "pushed.txt", "term_pushed.txt")
        git(repo, "commit", "-m", "pushed blobs")
        git(repo, "push", "origin", "main")
        git(repo, "checkout", "-b", "other-origin")
        other_bytes = b"only on another origin branch\n"
        (repo / "other.txt").write_bytes(other_bytes)
        git(repo, "add", "other.txt")
        git(repo, "commit", "-m", "other origin branch")
        git(repo, "push", "origin", "other-origin")
        git(repo, "checkout", "main")
        git(repo, "checkout", "-b", "local-only")
        local_bytes = b"only on unpushed local commit\n"
        (repo / "local.txt").write_bytes(local_bytes)
        git(repo, "add", "local.txt")
        git(repo, "commit", "-m", "local only")

        p_eq = self.write_work("ws-task-a/same_pushed.txt", "")
        p_eq.write_bytes(pushed_bytes); os.chmod(p_eq, 0o755)
        p_plus = self.write_work("ws-task-a/plus_one_byte.txt", "")
        p_plus.write_bytes(pushed_bytes + b"!")
        p_other = self.write_work("ws-task-a/same_other_origin.txt", "")
        p_other.write_bytes(other_bytes)
        p_loc = self.write_work("ws-task-a/same_local.txt", "")
        p_loc.write_bytes(local_bytes)
        p_term_body = self.write_work("ws-task-a/clean_path_term_body.txt", "")
        p_term_body.write_bytes(term_bytes)
        p_term_path = self.write_work("ws-task-a/가상학생갑-eq.txt", "")
        p_term_path.write_bytes(pushed_bytes)
        p_term_dir = self.write_work("ws-가상학생갑-dir/same.txt", "")
        p_term_dir.write_bytes(pushed_bytes)

        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        m = SUMMARY_RE.fullmatch(res.stdout.splitlines()[-1])
        self.assertIsNotNone(m, res.stdout)
        self.assertEqual(tuple(int(x) for x in m.groups()[1:8]), (3, 0, 2, 0, 2, 0, 0))
        self.assertNotIn("가상학생갑", res.stdout + res.stderr)
        self.assertIn("live-copy: dir (name left out) files=0 links=0 equal=0", res.stdout)

        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        plain = self.tmp / "equal.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        with tarfile.open(plain, "r:gz") as tf:
            names = tf.getnames()
            self.assertNotIn("work/ws-task-a/same_pushed.txt", names)
            self.assertNotIn("work/ws-task-a/clean_path_term_body.txt", names)
            self.assertNotIn("work/ws-task-a/가상학생갑-eq.txt", names)
            self.assertIn("work/ws-task-a/plus_one_byte.txt", names)
            self.assertIn("work/ws-task-a/same_other_origin.txt", names)
            self.assertIn("work/ws-task-a/same_local.txt", names)
            self.assertEqual(tf.extractfile("work/ws-task-a/plus_one_byte.txt").read(), pushed_bytes + b"!")
            self.assertEqual(tf.extractfile("work/ws-task-a/same_other_origin.txt").read(), other_bytes)
            self.assertEqual(tf.extractfile("work/ws-task-a/same_local.txt").read(), local_bytes)
            restore_txt = tf.extractfile("RESTORE.txt").read().decode("utf-8")
            equal_txt = tf.extractfile("EQUAL.txt").read().decode("utf-8")
        self.assertIn("refs/remotes/origin/main", restore_txt)
        self.assertNotIn("refs/remotes/origin/*", restore_txt)
        self.assertNotIn("가상학생갑", equal_txt)
        eq_lines = equal_txt.splitlines()
        self.assertEqual(len(eq_lines), 2)
        entries = {}
        for ln in eq_lines:
            bid, mode_s, rname, pjson = ln.split(" ", 3)
            entries[json.loads(pjson)] = (bid, mode_s, rname)
        self.assertEqual(set(entries), {"work/ws-task-a/clean_path_term_body.txt", "work/ws-task-a/same_pushed.txt"})
        bid, mode_s, rname = entries["work/ws-task-a/same_pushed.txt"]
        self.assertEqual((mode_s, rname), ("0755", "lifecycle-platform"))

        self.assertIn("lacks the files listed in EQUAL.txt", restore_txt)
        self.assertIn("chmod", restore_txt.split("\n1. ", 1)[0])
        self.assertIn("mkdir", restore_txt.split("\n1. ", 1)[0])
        extract = self.tmp / "eq-extract"; extract.mkdir(mode=0o700)
        with tarfile.open(plain, "r:gz") as tf:
            tf.extractall(extract, filter="data")
        clones = self.tmp / "eq-clones"; clones.mkdir()
        git(clones, "clone", str(bare), "lifecycle-platform")
        dest = self.tmp / "eq-dest"; dest.mkdir()
        step4_loop = "\n".join(restore_txt.split("\n4. ", 1)[1].splitlines()[1:])
        self.assertIn("while read -r ", step4_loop)
        self.assertIn("mkdir -p", step4_loop)
        loop_cmd = step4_loop.replace("<clones>", str(clones)).replace("<extract>", str(extract)).replace("<dest>", str(dest))
        subprocess.run(["bash", "-euo", "pipefail", "-c", loop_cmd], check=True, capture_output=True, text=True)
        restored = dest / "work" / "ws-task-a" / "same_pushed.txt"
        self.assertEqual(restored.read_bytes(), pushed_bytes)
        self.assertEqual(stat.S_IMODE(restored.stat().st_mode), 0o755)
        self.assertEqual((dest / "work" / "ws-task-a" / "clean_path_term_body.txt").read_bytes(), term_bytes)

    def test_equal_unreadable_repo_empty_set_stores_files_and_counts_unread(self) -> None:
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        body = (repo / "a.txt").read_bytes()
        f = self.write_work("ws-task-a/a.txt", ""); f.write_bytes(body)
        mod = load_script()
        tar_path = self.tmp / "unread-blobs.tar.gz"
        stats: dict[str, object] = {}
        with mock.patch.object(mod, "collect_remote_blobs", return_value=False):
            _, files, links, _, _, _, unread = mod.build_archive(self.work, self.repos, tar_path, self.tmp, stats=stats)
        self.assertEqual((files, links, stats.get("equal"), unread), (1, 0, 0, 1))
        with tarfile.open(tar_path, "r:gz") as tf:
            self.assertIn("work/ws-task-a/a.txt", tf.getnames())
            self.assertNotIn("EQUAL.txt", tf.getnames())

    def test_dir_report_lines_top_ten_and_redacted_name(self) -> None:
        db = make_student_db(self.tmp / "academy_memory.sqlite")
        for i in range(12):
            self.write_work(f"ws-d{i:02d}/f.txt", f"body-{i}\n")
        self.write_work("ws-가상학생갑-dir/f.txt", "secret\n")
        res = self.run_copy(academy_db=db)
        self.assertEqual(res.returncode, 0, res.stderr)
        lines = res.stdout.splitlines()
        dir_lines = [l for l in lines[:-1] if l.startswith("live-copy: dir ")]
        self.assertEqual(len(dir_lines), 10)
        self.assertTrue(SUMMARY_RE.fullmatch(lines[-1]), res.stdout)
        secs = []
        for l in dir_lines:
            m = re.fullmatch(r"live-copy: dir (\S+|\(name left out\)) files=\d+ links=\d+ equal=\d+ seconds=([0-9]+\.[0-9]+)", l)
            self.assertIsNotNone(m, l)
            secs.append(float(m.group(2)))
        self.assertEqual(secs, sorted(secs, reverse=True))
        self.assertNotIn("가상학생갑", res.stdout + res.stderr)

    def test_sigterm_during_walk_cleans_work_dir_and_exits_143(self) -> None:
        task = self.work / "ws-big"
        task.mkdir()
        payload = ("line-" + "x" * 120 + "\n") * 20
        for i in range(1500):
            (task / f"f{i:04d}.txt").write_text(f"{i}\n{payload}", encoding="utf-8")
        env = {**os.environ, "PATH": f"{self.bin_dir}:{os.environ['PATH']}", "FAKE_REMOTE_ROOT": str(self.remote), "AP_BACKUP_CONFIG": str(self.cfg)}
        proc = subprocess.Popen(
            ["python3", "-I", "-B", str(SCRIPT), "--work", str(self.work), "--archive", str(self.archive), "--repos", str(self.repos), "--state", str(self.state), "--archive-state", str(self.archive_state), "--academy-db", str(self.default_db)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env,
        )
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            works = list(self.state.glob(".work.*"))
            if works and any((w / "live-copy.tar.gz").exists() for w in works):
                break
            time.sleep(0.01)
        self.assertTrue(list(self.state.glob(".work.*")), "never entered walk")
        proc.send_signal(signal.SIGTERM)
        out, err = proc.communicate(timeout=10)
        self.assertEqual(proc.returncode, 143, f"stdout={out!r} stderr={err!r}")
        self.assertEqual(list(self.state.glob(".work.*")), [])

        pid_file = self.tmp / "fake-git.pid"
        fake_git = self.bin_dir / "git"
        fake_git.write_text(f"#!/bin/sh\necho $$ > {pid_file}\nexec sleep 60\n", encoding="utf-8")
        fake_git.chmod(0o755)
        (self.repos / "lifecycle-platform" / ".git").mkdir(parents=True)
        proc2 = subprocess.Popen(
            ["python3", "-I", "-B", str(SCRIPT), "--work", str(self.work), "--archive", str(self.archive), "--repos", str(self.repos), "--state", str(self.state), "--archive-state", str(self.archive_state), "--academy-db", str(self.default_db)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, env=env,
        )
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline and not pid_file.exists():
            time.sleep(0.02)
        self.assertTrue(pid_file.exists(), "fake git did not start")
        child_pid = int(pid_file.read_text(encoding="utf-8").strip())
        proc2.send_signal(signal.SIGTERM)
        proc2.wait(timeout=10)
        self.assertEqual(proc2.returncode, 143)
        self.assertEqual(list(self.state.glob(".work.*")), [])
        with self.assertRaises(ProcessLookupError):
            os.kill(child_pid, 0)

    def test_bench_3000_small_equal_files(self) -> None:
        bare, repo = self.tmp / "origin-bench.git", self.repos / "lifecycle-platform"
        bare.mkdir()
        git(bare, "init", "--bare", "-b", "main")
        git(self.repos, "clone", str(bare), "lifecycle-platform")
        task = self.work / "ws-bench"; task.mkdir()
        for i in range(3000):
            body = f"file {i} " + ("payload\n" * 40)
            (repo / f"f{i:04d}.txt").write_text(body, encoding="utf-8")
            (task / f"f{i:04d}.txt").write_text(body, encoding="utf-8")
        git(repo, "add", "."); git(repo, "commit", "-m", "bench"); git(repo, "push", "-u", "origin", "main")
        mod = load_script()
        stats: dict[str, object] = {}
        t0 = time.monotonic()
        res = mod.build_archive(self.work, self.repos, self.tmp / "bench.tar.gz", self.tmp, stats=stats)
        dt = time.monotonic() - t0
        rss_mb = resource.getrusage(resource.RUSAGE_SELF).ru_maxrss / 1024.0
        print(f"\nAFTER: seconds={dt:.3f} files={res[1]} links={res[2]} equal={stats.get('equal')} unread={res[-1]} rss_mb={rss_mb:.1f}")
        self.assertEqual((res[1], res[2], stats.get("equal"), res[-1]), (0, 0, 3000, 0))

    def test_skips_terms_from_second_roster_and_fails_on_unreadable_roster(self) -> None:
        roster_dir = self.tmp / "pupil-terms"
        roster_dir.mkdir()
        (roster_dir / "roster-studio.json").write_text(
            json.dumps(
                [
                    {"student_name": "가상둘째"},
                    {"student_name": "Qexel Vorn"},
                    {"student_id": "999-0000-0123"},
                    {"student_id": "99900000123"},
                ],
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        # Non-roster file in the same directory is ignored.
        (roster_dir / "notes.json").write_text("not json", encoding="utf-8")

        self.write_work("ws-task-a/clean.md", "plain engineering doc\n")
        self.write_work("ws-task-a/hit-ko.txt", "memo for 가상둘째\n")
        self.write_work("ws-task-a/hit-en.txt", "memo for qexel vorn\n")
        self.write_work("ws-task-a/hit-id.txt", "phone 99900000123 here\n")
        self.write_work("ws-task-a/가상둘째-note.md", "clean body\n")

        res = self.run_copy(roster_dir=roster_dir)
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertIn("skipped=4", res.stdout)
        for leak in ("가상둘째", "Qexel Vorn", "999-0000-0123", "99900000123", "hit-ko", "hit-en", "hit-id"):
            self.assertNotIn(leak, res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, {"ws-task-a/clean.md"})

        # Unreadable roster file fails with exit 3 student_terms_failed.
        bad_dir = self.tmp / "bad-roster"
        bad_dir.mkdir()
        (bad_dir / "roster-studio.json").write_text("{not json", encoding="utf-8")
        fail_res = self.run_copy(roster_dir=bad_dir)
        self.assertEqual(fail_res.returncode, 3)
        self.assertIn("student_terms_failed", fail_res.stderr)

        # Symlink roster file fails with exit 3 student_terms_failed.
        link_dir = self.tmp / "link-roster"
        link_dir.mkdir()
        (link_dir / "roster-studio.json").symlink_to(roster_dir / "roster-studio.json")
        link_res = self.run_copy(roster_dir=link_dir)
        self.assertEqual(link_res.returncode, 3)
        self.assertIn("student_terms_failed", link_res.stderr)

        # Non-list roster file fails with exit 3 student_terms_failed.
        obj_dir = self.tmp / "obj-roster"
        obj_dir.mkdir()
        (obj_dir / "roster-studio.json").write_text('{"student_name":"Qexel Vorn"}', encoding="utf-8")
        obj_res = self.run_copy(roster_dir=obj_dir)
        self.assertEqual(obj_res.returncode, 3)
        self.assertIn("student_terms_failed", obj_res.stderr)

    def test_equal_skips_path_named_only_by_second_roster(self) -> None:
        roster_dir = self.tmp / "pupil-terms-eq"
        roster_dir.mkdir()
        (roster_dir / "roster-studio.json").write_text(
            json.dumps([{"student_name": "가상둘째"}], ensure_ascii=False),
            encoding="utf-8",
        )
        self.make_repo("lifecycle-platform", False)
        repo = self.repos / "lifecycle-platform"
        pushed_bytes = b"shared origin blob\n" * 5
        (repo / "pushed.txt").write_bytes(pushed_bytes)
        git(repo, "add", "pushed.txt")
        git(repo, "commit", "-m", "pushed")
        git(repo, "push", "origin", "main")

        self.write_work("ws-task-a/same_clean.txt", "").write_bytes(pushed_bytes)
        self.write_work("ws-task-a/가상둘째-eq.txt", "").write_bytes(pushed_bytes)
        self.write_work("ws-가상둘째-dir/same.txt", "").write_bytes(pushed_bytes)

        res = self.run_copy(roster_dir=roster_dir)
        self.assertEqual(res.returncode, 0, res.stderr)
        m = SUMMARY_RE.fullmatch(res.stdout.splitlines()[-1])
        self.assertIsNotNone(m, res.stdout)
        self.assertEqual(tuple(int(x) for x in m.groups()[1:8]), (0, 0, 1, 0, 2, 0, 0))
        self.assertNotIn("가상둘째", res.stdout + res.stderr)
        self.assertIn("live-copy: dir (name left out) files=0 links=0 equal=0", res.stdout)

        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        plain = self.tmp / "equal-roster2.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        with tarfile.open(plain, "r:gz") as tf:
            names = tf.getnames()
            self.assertNotIn("work/ws-task-a/가상둘째-eq.txt", names)
            self.assertNotIn("work/ws-가상둘째-dir/same.txt", names)
            equal_txt = tf.extractfile("EQUAL.txt").read().decode("utf-8")
        self.assertNotIn("가상둘째", equal_txt)
        eq_paths = {json.loads(ln.split(" ", 3)[3]) for ln in equal_txt.splitlines()}
        self.assertEqual(eq_paths, {"work/ws-task-a/same_clean.txt"})

    def test_interrupted_inside_fdopen_propagates_and_closes_fd(self) -> None:
        sample = self.write_work("ws-task-a/stop-fdopen.txt", "small\n")
        mod = load_script()
        tar_path = self.tmp / "stop-fdopen.tar.gz"
        real_fdopen = os.fdopen
        noted: list[int] = []
        def interrupting_fdopen(fd, *a, **kw):
            fh = real_fdopen(fd, *a, **kw)
            fh.close()
            noted.append(fd)
            raise mod.Interrupted(signal.SIGTERM)
        with tarfile.open(tar_path, "w:gz") as tar, mock.patch("os.fdopen", side_effect=interrupting_fdopen):
            with self.assertRaises(mod.Interrupted) as ctx:
                mod.add_live_file(tar, str(sample), "work/ws-task-a/stop-fdopen.txt", self.tmp / ".spool")
        self.assertEqual(ctx.exception.signum, signal.SIGTERM)
        self.assertEqual(len(noted), 1)
        with self.assertRaises(OSError) as fstat_ctx:
            os.fstat(noted[0])
        self.assertEqual(fstat_ctx.exception.errno, errno.EBADF)

    def test_pg_store_filtering_and_refusals(self) -> None:
        pg_dir = self.tmp / "pg-store"; pg_dir.mkdir()
        db = make_student_db(pg_dir / "academy_memory.sqlite", name="가상구식학생", slug="stale-lite-01", sid="7001111")
        sock_dir = Path(tempfile.mkdtemp(prefix="lcp."))
        self.addCleanup(shutil.rmtree, sock_dir, True)
        marker = pg_dir / "backend.json"
        marker.write_bytes(make_pg_marker(sock_dir, 5432))
        pg_rows = [("pg-only-01", json.dumps({"name": {"kind": "text", "value": "가상피지학생"}, "slug": "pg-only-01", "student_id": "8002222"}))]
        self.write_work("ws-task-a/clean.md", "plain\n")
        self.write_work("ws-task-a/pg-hit.txt", "note for 가상피지학생\n")
        self.write_work("ws-task-a/sqlite-only.txt", "note for 가상구식학생\n")

        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows) as srv:
            res = self.run_copy(academy_db=db)
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(len(srv.queries), 1)
        self.assertIn("skipped=1", res.stdout)
        self.assertNotIn("가상피지학생", res.stdout + res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        restored = {str(p.relative_to(out / "work")) for p in (out / "work").rglob("*") if p.is_file()}
        self.assertEqual(restored, {"ws-task-a/clean.md", "ws-task-a/sqlite-only.txt"})

        # Clear remote so subsequent refusal checks prove nothing is packed or sent.
        shutil.rmtree(self.remote); self.remote.mkdir()

        def assert_refused(code: str) -> None:
            self.assertEqual(list(self.remote.rglob("*")), [])
            self.assertEqual(list(self.state.glob(".work.*")), [])

        # No server.
        r = self.run_copy(academy_db=db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_unreadable", r.stderr); assert_refused("no_server")

        # Server error.
        with FakePgUnixServer(sock_dir, 5432, error_code="42P01"):
            r = self.run_copy(academy_db=db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_unreadable", r.stderr); self.assertNotIn("secret-must-not-leak", r.stdout + r.stderr); assert_refused("server_error")

        # Cut connection mid-rows.
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows, cut_after_rows=1):
            r = self.run_copy(academy_db=db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_unreadable", r.stderr); assert_refused("cut")

        # Marker missing domain.
        marker.write_bytes(make_pg_marker(sock_dir, 5432, domains=[{"name": "other_domain", "pg_schema": "other_domain"}]))
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows):
            r = self.run_copy(academy_db=db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_unreadable", r.stderr); assert_refused("no_domain")

        # Marker changed during query -> store_moved.
        marker.write_bytes(make_pg_marker(sock_dir, 5432))
        def flip_marker(_sql: str) -> None:
            marker.write_text('{"backend":"sqlite"}', encoding="utf-8")
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows, on_query=flip_marker):
            r = self.run_copy(academy_db=db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_moved", r.stderr); assert_refused("flip")

        # Missing store, empty store, invalid marker.
        missing_db = self.tmp / "missing-store" / "academy_memory.sqlite"
        r = self.run_copy(academy_db=missing_db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_unreadable", r.stderr); assert_refused("missing")

        empty_dir = self.tmp / "empty-store"; empty_dir.mkdir()
        empty_db = empty_dir / "academy_memory.sqlite"
        con = sqlite3.connect(empty_db); con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)"); con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)"); con.commit(); con.close()
        r = self.run_copy(academy_db=empty_db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_empty", r.stderr); assert_refused("empty")

        (empty_dir / "backend.json").write_text("{bad", encoding="utf-8")
        r = self.run_copy(academy_db=empty_db)
        self.assertEqual(r.returncode, 3); self.assertIn("student_terms_failed", r.stderr); self.assertIn("store_moved", r.stderr); assert_refused("invalid")

    def test_check_store_without_config_and_help(self) -> None:
        help_res = subprocess.run(["python3", "-I", "-B", str(SCRIPT), "--help"], capture_output=True, text=True)
        self.assertEqual(help_res.returncode, 0); self.assertIn("--check-store", help_res.stdout)

        absent_state = self.tmp / "no-state"
        env = {**os.environ, "AP_BACKUP_CONFIG": str(self.tmp / "no-backup-config.json")}
        def run_check(adb: Path) -> subprocess.CompletedProcess[str]:
            return subprocess.run(["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(adb), "--state", str(absent_state)], capture_output=True, text=True, env=env)

        r_lite = run_check(self.default_db)
        self.assertEqual(r_lite.returncode, 0, r_lite.stderr); self.assertEqual(len(r_lite.stdout.splitlines()), 1)
        self.assertEqual(json.loads(r_lite.stdout), {"ok": True, "store": "sqlite", "pupils": 1})
        self.assertFalse(absent_state.exists())
        for leak in ("가상기본학생", "synth-default-00", "99990001"):
            self.assertNotIn(leak, r_lite.stdout + r_lite.stderr)

        pg_dir = self.tmp / "pg-check"; pg_dir.mkdir()
        pg_db = pg_dir / "academy_memory.sqlite"
        sock_dir = Path(tempfile.mkdtemp(prefix="lcc."))
        self.addCleanup(shutil.rmtree, sock_dir, True)
        marker = pg_dir / "backend.json"; marker.write_bytes(make_pg_marker(sock_dir, 5432))
        rows = [("k-1", json.dumps({"name": "Pg Secret One"})), ("k-1", json.dumps({"name": "Pg Secret Old"})), ("k-2", json.dumps({"name": "Pg Secret Two"}))]
        with FakePgUnixServer(sock_dir, 5432, rows=rows):
            r_pg = run_check(pg_db)
        self.assertEqual(r_pg.returncode, 0, r_pg.stderr); self.assertEqual(len(r_pg.stdout.splitlines()), 1)
        self.assertEqual(json.loads(r_pg.stdout), {"ok": True, "store": "postgresql", "pupils": 2})
        self.assertFalse(absent_state.exists())
        for leak in ("Pg Secret One", "Pg Secret Two", "k-1", "k-2"):
            self.assertNotIn(leak, r_pg.stdout + r_pg.stderr)

        r_unavail = run_check(pg_db)
        self.assertEqual(r_unavail.returncode, 1); self.assertEqual(len(r_unavail.stdout.splitlines()), 1)
        self.assertEqual(json.loads(r_unavail.stdout), {"ok": False, "error": {"code": "store_unreadable"}})

        with FakePgUnixServer(sock_dir, 5432, rows=[]):
            r_empty = run_check(pg_db)
        self.assertEqual(r_empty.returncode, 1); self.assertEqual(len(r_empty.stdout.splitlines()), 1)
        self.assertEqual(json.loads(r_empty.stdout), {"ok": False, "error": {"code": "store_empty"}})

        marker.write_text("{bad", encoding="utf-8")
        r_moved = run_check(pg_db)
        self.assertEqual(r_moved.returncode, 1); self.assertEqual(len(r_moved.stdout.splitlines()), 1)
        self.assertEqual(json.loads(r_moved.stdout), {"ok": False, "error": {"code": "store_moved"}})
        self.assertFalse(absent_state.exists())

    def test_wal_store_read_without_sidecars_and_with_uncheckpointed_wal(self) -> None:
        wal_dir = self.tmp / "wal-store"
        wal_dir.mkdir()
        wal_db = wal_dir / "academy_memory.sqlite"
        con = sqlite3.connect(wal_db)
        con.execute("PRAGMA journal_mode=WAL")
        con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
        con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
        con.execute(
            "INSERT INTO heads VALUES (?, ?, ?)",
            ("student", "wal-alpha-01", json.dumps({"name": "가상월알파", "slug": "wal-alpha-01", "student_id": "9100001"})),
        )
        con.commit()
        con.close()
        self.assertEqual(sorted(p.name for p in wal_dir.iterdir()), ["academy_memory.sqlite"])
        before_bytes = wal_db.read_bytes()

        absent_state = self.tmp / "wal-no-state"
        check_env = {**os.environ, "AP_BACKUP_CONFIG": str(self.tmp / "no-backup-config.json")}
        r_check = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(wal_db), "--state", str(absent_state)],
            capture_output=True, text=True, env=check_env,
        )
        self.assertEqual(r_check.returncode, 0, r_check.stderr)
        self.assertEqual(json.loads(r_check.stdout), {"ok": True, "store": "sqlite", "pupils": 1})
        self.assertEqual(sorted(p.name for p in wal_dir.iterdir()), ["academy_memory.sqlite"])
        self.assertEqual(wal_db.read_bytes(), before_bytes)

        self.write_work("ws-task-a/clean.md", "plain\n")
        self.write_work("ws-task-a/alpha.txt", "note for 가상월알파\n")
        r_run = self.run_copy(academy_db=wal_db)
        self.assertEqual(r_run.returncode, 0, r_run.stderr)
        self.assertIn("skipped=1", r_run.stdout)
        self.assertEqual(sorted(p.name for p in wal_dir.iterdir()), ["academy_memory.sqlite"])
        self.assertEqual(wal_db.read_bytes(), before_bytes)

        # Pupil only in uncheckpointed -wal file is read by --check-store and normal run.
        writer = sqlite3.connect(wal_db, isolation_level=None)
        self.addCleanup(writer.close)
        writer.execute("PRAGMA wal_autocheckpoint=0")
        writer.execute("BEGIN IMMEDIATE")
        writer.execute(
            "INSERT INTO heads VALUES (?, ?, ?)",
            ("student", "wal-beta-02", json.dumps({"name": "가상월베타", "slug": "wal-beta-02", "student_id": "9100002"})),
        )
        writer.execute("COMMIT")
        wal_sidecar = wal_dir / "academy_memory.sqlite-wal"
        self.assertTrue(wal_sidecar.is_file() and wal_sidecar.stat().st_size > 0)
        with sqlite3.connect(f"{wal_db.resolve().as_uri()}?mode=ro&immutable=1", uri=True) as imm:
            self.assertEqual(imm.execute("SELECT count(*) FROM heads").fetchone()[0], 1)

        r_wal_check = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(wal_db), "--state", str(absent_state)],
            capture_output=True, text=True, env=check_env,
        )
        self.assertEqual(r_wal_check.returncode, 0, r_wal_check.stderr)
        self.assertEqual(json.loads(r_wal_check.stdout), {"ok": True, "store": "sqlite", "pupils": 2})

        self.write_work("ws-task-a/beta.txt", "note for 가상월베타\n")
        r_wal_run = self.run_copy(academy_db=wal_db)
        self.assertEqual(r_wal_run.returncode, 0, r_wal_run.stderr)
        self.assertIn("skipped=2", r_wal_run.stdout)

    def test_wal_store_retries_on_concurrent_change_and_fails_after_three(self) -> None:
        wal_dir = self.tmp / "wal-retry"
        wal_dir.mkdir()
        wal_db = wal_dir / "academy_memory.sqlite"
        con = sqlite3.connect(wal_db)
        con.execute("PRAGMA journal_mode=WAL")
        con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
        con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
        con.execute(
            "INSERT INTO heads VALUES (?, ?, ?)",
            ("student", "lc-retry-1", json.dumps({"name": "가상재시도일", "student_id": "9200001"})),
        )
        con.commit()
        con.close()

        driver = f"""
import importlib.machinery, importlib.util, io, json, os, pathlib, sqlite3, sys
loader = importlib.machinery.SourceFileLoader("ap_live_copy", {str(SCRIPT)!r})
spec = importlib.util.spec_from_loader(loader.name, loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
db = pathlib.Path({str(wal_db)!r})
mode = sys.argv[1]
real_connect = sqlite3.connect
state = {{"calls": 0}}

def mutate(seq):
    c = real_connect(db)
    c.execute(
        "INSERT INTO heads VALUES (?, ?, ?)",
        ("student", f"lc-retry-new-{{seq}}", json.dumps({{"name": f"가상신규{{seq}}", "student_id": f"920001{{seq}}"}})),
    )
    c.commit()
    c.execute("PRAGMA wal_checkpoint(TRUNCATE)")
    c.close()
    st = os.lstat(db)
    os.utime(db, ns=(st.st_atime_ns, st.st_mtime_ns + 1_000_000))

class CursorProxy:
    def __init__(self, cur):
        self._cur = cur
    def fetchall(self):
        rows = self._cur.fetchall()
        state["calls"] += 1
        if mode == "always" or state["calls"] == 1:
            mutate(state["calls"])
        return rows

class ConnProxy:
    def __init__(self, conn):
        self._conn = conn
    def execute(self, *a, **kw):
        return CursorProxy(self._conn.execute(*a, **kw))
    def close(self):
        self._conn.close()

sqlite3.connect = lambda *a, **kw: ConnProxy(real_connect(*a, **kw))
err = io.StringIO()
orig_stderr = sys.stderr
try:
    sys.stderr = err
    terms = mod.load_student_terms(db, pathlib.Path({str(self.work)!r}))
    print(json.dumps({{"ok": True, "calls": state["calls"], "has_new": mod.has_term("가상신규1".encode("utf-8"), terms)}}))
except SystemExit as exc:
    print(json.dumps({{"ok": False, "rc": exc.code, "err": err.getvalue().strip(), "calls": state["calls"]}}))
finally:
    sys.stderr = orig_stderr
"""
        r_once = subprocess.run(["python3", "-I", "-B", "-c", driver, "once"], capture_output=True, text=True)
        self.assertEqual(r_once.returncode, 0, r_once.stderr)
        self.assertEqual(json.loads(r_once.stdout), {"ok": True, "calls": 2, "has_new": True})

        r_always = subprocess.run(["python3", "-I", "-B", "-c", driver, "always"], capture_output=True, text=True)
        self.assertEqual(r_always.returncode, 0, r_always.stderr)
        self.assertEqual(
            json.loads(r_always.stdout),
            {"ok": False, "rc": 3, "err": "live-copy: student_terms_failed: store_unreadable", "calls": 3},
        )

    def test_archive_state_members_truncation_unfiltered_and_errors(self) -> None:
        self.write_work("ws-task-a/keep.txt", "keep\n")
        astate = self.tmp / "arch-state"; astate.mkdir(mode=0o700)
        log_full = '{"id":"r1","note":"가상기본학생"}\n{"id":"r2","partial"'
        (astate / "log.jsonl").write_text(log_full, encoding="utf-8")
        m_bytes = b"\x1f\x8b\x08\x00" + "가상기본학생-synth-manifest".encode("utf-8")
        m_name = "session-records-가상기본학생.manifest.gz"
        (astate / m_name).write_bytes(m_bytes); os.chmod(astate / m_name, 0o644)
        (astate / "lock").write_bytes(b""); (astate / "hook.lock").write_bytes(b"")
        (astate / "hook-last.json").write_text('{"ok":true}', encoding="utf-8")
        (astate / ".manifest.gz").write_bytes(b"bare")
        (astate / "outside.txt").write_text("no", encoding="utf-8")
        (astate / "sub.manifest.gz").mkdir(); (astate / "sub.manifest.gz" / "nested.manifest.gz").write_bytes(b"n")
        outside = self.tmp / "out.manifest.gz"; outside.write_bytes(b"link")
        (astate / "link.manifest.gz").symlink_to(outside)

        res = self.run_copy(archive_state=astate)
        self.assertEqual(res.returncode, 0, res.stderr)
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir())
        plain = self.tmp / "astate.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        with tarfile.open(plain, "r:gz") as tf:
            members = {ti.name: ti for ti in tf.getmembers()}
            astate_names = sorted(n for n in members if n.startswith("archive-state/"))
            self.assertEqual(astate_names, ["archive-state/log.jsonl", f"archive-state/{m_name}"])
            for name in astate_names:
                ti = members[name]
                self.assertEqual((ti.type, ti.mode, ti.uid, ti.gid), (tarfile.REGTYPE, 0o600, 0, 0))
            self.assertEqual(tf.extractfile("archive-state/log.jsonl").read(), b'{"id":"r1","note":"\xea\xb0\x80\xec\x83\x81\xea\xb8\xb0\xeb\xb3\xb8\xed\x95\x99\xec\x83\x9d"}\n')
            self.assertEqual(tf.extractfile(f"archive-state/{m_name}").read(), m_bytes)
            rtxt = tf.extractfile("RESTORE.txt").read().decode("utf-8")
            self.assertIn("AP_ARCHIVE_STATE", rtxt)
            self.assertIn("ap-archive restore <id> --into <empty directory> --key-file <path>", rtxt)

        # Missing and symlinked archive-state count as unread (exit 4) without stopping the rest.
        for bad_label, bad_state in (("missing", self.tmp / "no-arch-state"), ("symlink", self.tmp / "link-arch-state")):
            with self.subTest(bad_state=bad_label):
                if bad_label == "symlink": bad_state.symlink_to(astate)
                r_bad = self.run_copy(archive_state=bad_state)
                self.assertEqual(r_bad.returncode, 4, r_bad.stderr)
                self.assertEqual(parse_summary(r_bad.stdout, state="partial"), (1, 0, 0, 0, 0, 1))
                (self.tmp / "restored.tar.gz").unlink(missing_ok=True)
                enc_name = r_bad.stdout.splitlines()[-1].split()[2]
                out = self.restore(self.remote / "gdrive-lifecycle" / "vps-live-copy-enc" / enc_name)
                self.assertEqual((out / "work" / "ws-task-a" / "keep.txt").read_text(encoding="utf-8"), "keep\n")

        # Unreadable manifest counts as unread without stopping other archive-state members;
        # log.jsonl growth past its opening size is capped and cut after the last newline.
        mod = load_script()
        bad_m = astate / "zz-denied.manifest.gz"; bad_m.write_bytes(b"denied")
        (astate / "log.jsonl").write_bytes(b'{"id":"a"}\n{"id":"b"}\n{"id":"grown"}\n')
        real_open, real_fstat = os.open, os.fstat
        def deny_one(path, flags, *a, **kw):
            if os.fsdecode(path) == "zz-denied.manifest.gz": raise PermissionError(errno.EACCES, "denied")
            return real_open(path, flags, *a, **kw)
        def smaller_log_fstat(fd):
            st = real_fstat(fd)
            if os.path.samefile(fd, astate / "log.jsonl"):
                return os.stat_result((st.st_mode, st.st_ino, st.st_dev, st.st_nlink, st.st_uid, st.st_gid, 16, st.st_atime, st.st_mtime, st.st_ctime), {"st_mtime_ns": st.st_mtime_ns})
            return st
        tar_err = self.tmp / "astate-err.tar.gz"
        with mock.patch("os.open", side_effect=deny_one), mock.patch("os.fstat", side_effect=smaller_log_fstat):
            _, files, _, _, _, _, unread = mod.build_archive(self.work, self.repos, tar_err, self.tmp, archive_state=astate)
        self.assertEqual((files, unread), (3, 1))
        with tarfile.open(tar_err, "r:gz") as tf:
            self.assertEqual(tf.extractfile("archive-state/log.jsonl").read(), b'{"id":"a"}\n')
            self.assertEqual(tf.extractfile(f"archive-state/{m_name}").read(), m_bytes)

    def test_archive_state_round_trip_with_ap_archive_restore(self) -> None:
        arch_bin = self.tmp / "arch-bin"; arch_bin.mkdir()
        arch_remote = self.tmp / "arch-remote"; (arch_remote / "r").mkdir(parents=True)
        (arch_bin / "rclone").write_text(
            "#!/usr/bin/env python3\nimport hashlib,json,os,shutil,sys\nroot=os.environ['AR_REMOTE'];v=sys.argv[1]\n"
            "p=lambda s: os.path.join(root,*s.split(':',1))\n"
            "if v=='lsjson':\n d=p(sys.argv[-1]); sys.exit(3) if not os.path.isdir(d) else None; "
            "print(json.dumps([{'Path':n,'Name':n,'Size':os.path.getsize(os.path.join(d,n)),'IsDir':False,'Hashes':{'md5':hashlib.md5(open(os.path.join(d,n),'rb').read()).hexdigest()},'ID':'id-'+n} for n in sorted(os.listdir(d))]))\n"
            "elif v=='rcat': f=p(sys.argv[2]); os.makedirs(os.path.dirname(f),exist_ok=True); open(f,'wb').write(sys.stdin.buffer.read())\n"
            "elif v=='cat': sys.stdout.buffer.write(open(p(sys.argv[2]),'rb').read())\n"
            "else: sys.exit(9)\n", encoding="utf-8")
        (arch_bin / "gpg").write_text(
            "#!/usr/bin/env python3\nimport hashlib,os,shutil,sys\na=sys.argv[1:]\n"
            "if '--version' in a: print('gpg (GnuPG) 2.4.4-fake'); sys.exit(0)\n"
            "h=a[a.index('--homedir')+1]; rot=bytes((b+128)%256 for b in range(256))\n"
            "if '--encrypt' in a: rf=a[a.index('--recipient-file')+1]; sys.stdout.buffer.write(b'\\x85FAKEPGP '+hashlib.sha256(open(rf,'rb').read()).hexdigest().encode()+b'\\n'+sys.stdin.buffer.read().translate(rot))\n"
            "elif '--import' in a: shutil.copyfile(a[a.index('--import')+1], os.path.join(h,'k'))\n"
            "elif '--decrypt' in a: want=open(os.path.join(h,'k'),'rb').read().strip().removeprefix(b'KEY '); hdr,body=sys.stdin.buffer.read().split(b'\\n',1); sys.exit(2) if hdr!=b'\\x85FAKEPGP '+want else sys.stdout.buffer.write(body.translate(rot))\n"
            "else: sys.exit(9)\n", encoding="utf-8")
        (arch_bin / "gpgconf").write_text("#!/bin/sh\nexit 0\n", encoding="utf-8")
        if not shutil.which("zstd"):
            (arch_bin / "zstd").write_text(
                "#!/usr/bin/env python3\nimport sys\na=sys.argv[1:]\n"
                "if a==['--version']: print('zstd v1.5.5-fake')\n"
                "elif a==['-q','-c']: sys.stdout.buffer.write(b'FAKEZSTD\\n'+sys.stdin.buffer.read())\n"
                "elif a==['-d','-q','-c']: d=sys.stdin.buffer.read(); sys.exit(1) if not d.startswith(b'FAKEZSTD\\n') else sys.stdout.buffer.write(d[9:])\n"
                "else: sys.exit(9)\n", encoding="utf-8")
            (arch_bin / "zstd").chmod(0o755)
        for nm in ("rclone", "gpg", "gpgconf"): (arch_bin / nm).chmod(0o755)

        rcp = self.tmp / "arch.pub"; rcp.write_text("PUBKEY-RT\n", encoding="utf-8")
        key = self.tmp / "arch.key"; key.write_text(f"KEY {sha256(rcp)}\n", encoding="utf-8")
        acfg = self.tmp / "arch-cfg.json"; acfg.write_text(json.dumps({"remote": "r:vps-store-backup-enc", "recipient": str(rcp)}), encoding="utf-8")
        sess_root = self.tmp / "sessions"; sfile = sess_root / "projects" / "p1" / "s1.jsonl"
        sfile.parent.mkdir(parents=True); sfile.write_bytes(b'{"s":"roundtrip"}\n'); os.utime(sfile, (1760000000, 1760000000))
        src_state = self.tmp / "arch-src-state"; src_state.mkdir(mode=0o700)
        (src_state / "held-paths.json").write_text('{"schema_version":1,"held":[]}\n', encoding="utf-8")
        os.chmod(src_state / "held-paths.json", 0o600)
        aenv = {**os.environ, "PATH": f"{arch_bin}:{os.environ['PATH']}", "AR_REMOTE": str(arch_remote), "AP_BACKUP_CONFIG": str(acfg), "AP_ARCHIVE_STATE": str(src_state), "AP_ARCHIVE_ROOTS": str(sess_root), "AP_ARCHIVE_NOW": "2026-12-11T14:00:00Z"}
        up = subprocess.run(["python3", "-I", "-B", str(REPO / "scripts" / "ap-archive"), "upload", "session-records"], capture_output=True, text=True, env=aenv)
        self.assertEqual(up.returncode, 0, up.stderr)
        aid = json.loads(up.stdout)["id"]

        res = self.run_copy(archive_state=src_state)
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        new_state = self.tmp / "arch-restored-state"; shutil.copytree(out / "archive-state", new_state); os.chmod(new_state, 0o700)
        into = self.tmp / "arch-into"; into.mkdir()
        renv = {**aenv, "AP_ARCHIVE_STATE": str(new_state)}
        rst = subprocess.run(["python3", "-I", "-B", str(REPO / "scripts" / "ap-archive"), "restore", aid, "--into", str(into), "--key-file", str(key)], capture_output=True, text=True, env=renv)
        self.assertEqual(rst.returncode, 0, rst.stderr)
        self.assertEqual((into / str(sfile).lstrip("/")).read_bytes(), b'{"s":"roundtrip"}\n')

    def _write_host(self, root: Path, rel: str, body: str | bytes) -> Path:
        p = root / rel; p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(body) if isinstance(body, bytes) else p.write_text(body, encoding="utf-8")
        return p

    def test_host_state_copies_listed_files_dropins_and_rclone_allowlist(self) -> None:
        self.write_work("ws-task-a/keep.txt", "keep\n"); hr = self.tmp / "inv-host"
        files = {
            "etc/agent-platform/backup.json": '{"remote":"example:enc"}\n', "etc/agent-platform/backup-academy.json": '{"store":"acad"}\n',
            "etc/agent-platform/backup-recipient.asc": self.recipient.read_text(encoding="utf-8"),
            "etc/agent-platform/deliver.json": '{"repository":"org/repo"}\n', "etc/agent-platform/cloud-cost.json": '{"krw_per_usd":1400}\n',
            "etc/agent-platform/credit-feed.json": '{"pools":{"p1":{"credit_id":"SYNTH-0001"}}}\n', "etc/agent-platform/observatory-allow.json": '{"logins":["u"]}\n',
            "etc/agent-platform/protected-worktrees.json": '{"paths":["/tmp/wt"]}\n', "etc/host-firewall.d/tailnet.nft": "define ont_allow_v4 = { 100.64.0.2 }\n",
            "var/lib/ontology-platform/ont/v2/backend.json": '{"backend":"postgresql"}\n', "var/lib/ontology-platform/academy/backend.json": '{"backend":"sqlite"}\n',
            "var/lib/agent-platform/archive/held-paths.json": '{"held":[]}\n', "etc/systemd/system/ap-watch.service.d/path.conf": "[Service]\nEnvironment=PATH=/usr/bin\n",
            "etc/systemd/system/ont-serve.service.d/mem.conf": "[Service]\nMemoryMax=512M\n", "etc/gitconfig": "[core]\n\tautocrlf = false\n",
        }
        for rel, body in files.items(): self._write_host(hr, rel, body)
        for rel, body in (("etc/agent-platform/credentials/fake.key", "INVENTED_CRED\n"), ("etc/agent-platform/edu-ops-pdf.env", "PDF_SECRET=INVENTED_ENV\n"), ("etc/agent-platform/edu-ops-print.env", "PRINT_SECRET=INVENTED_ENV\n"), ("etc/agent-platform/new-setting.json", '{"x":1}\n'), ("etc/host-firewall.d/extra.secret", "INVENTED_FW\n"), ("etc/systemd/system/ssh.service.d/local.conf", "[Service]\n"), ("etc/systemd/system/ap-watch.service.d/ignore.txt", "no\n"), ("etc/systemd/system/ap-watch.service.d/cred.secret", "INVENTED_SD\n")):
            self._write_host(hr, rel, body)
        fake_gh, fake_tok = "ghp_" + "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8", "ya29.INVENTED_ACCESS_TOKEN_1234567890"
        self._write_host(hr, "root/.config/rclone/rclone.conf", f"[synth-remote]\ntype = drive\nclient_secret = INVENTED_CS\ntoken = {fake_tok}\nextra = {fake_gh}\nroot_folder_id = 1aBcDeFgHiJkLmNoPqRsTuVwXyZ012345\n\n[other-remote]\ntype = local\nroot_folder_id =\nsecret_pass = INVENTED_PASS\n\n[bad name]\ntype = drive\n")
        res = self.run_copy(host_root=hr); self.assertEqual(res.returncode, 0, res.stderr)
        enc = next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()); plain = self.tmp / "host-state.tar.gz"
        subprocess.run(["gpg", "--homedir", str(self.gnupg), "--batch", "--no-tty", "--quiet", "--pinentry-mode", "loopback", "--passphrase", "", "--decrypt", "--output", str(plain), "--", str(enc)], check=True, capture_output=True)
        with tarfile.open(plain, "r:gz") as tf:
            members = {ti.name: ti for ti in tf.getmembers()}; hs = {n for n in members if n.startswith("host-state/")}
            expected = {f"host-state/{rel}" for rel in files} | {"host-state/rclone.txt", "host-state/ABSENT.txt"}
            self.assertEqual(hs, expected)
            for name in expected: self.assertEqual((members[name].type, members[name].mode), (tarfile.REGTYPE, 0o600), name)
            for rel, body in files.items(): self.assertEqual(tf.extractfile(f"host-state/{rel}").read().decode("utf-8"), body, rel)
            self.assertEqual(tf.extractfile("host-state/rclone.txt").read().decode("utf-8"), "[other-remote]\ntype = local\n[synth-remote]\ntype = drive\nroot_folder_id = 1aBcDeFgHiJkLmNoPqRsTuVwXyZ012345\n")
            self.assertEqual(tf.extractfile("host-state/ABSENT.txt").read().decode("utf-8").splitlines(), [
                "host-state/etc/agent-platform/edu-ops-pdf.env not_listed",
                "host-state/etc/agent-platform/edu-ops-print.env not_listed",
                "host-state/etc/agent-platform/new-setting.json not_listed",
                "host-state/etc/host-firewall.d/extra.secret holds_a_credential",
                "host-state/etc/systemd/system/ap-watch.service.d/cred.secret holds_a_credential",
                '"host-state/rclone.txt/bad name" bad_name',
            ])
            rtxt = tf.extractfile("RESTORE.txt").read().decode("utf-8"); self.assertIn("host-state/", rtxt); self.assertIn("host-state/ABSENT.txt", rtxt)
            self.assertIn("ont/v2/backend.json (mode 0600; after the stores are restored)", rtxt); self.assertIn("academy/backend.json (mode 0600; after the stores are restored)", rtxt)
            self.assertIn("student_term", rtxt); self.assertNotIn("edu-ops-", rtxt)
            all_bytes = b"".join(tf.extractfile(n).read() for n in hs)
        for leak in (fake_gh, fake_tok, "INVENTED_CRED", "INVENTED_ENV", "INVENTED_FW", "INVENTED_SD", "INVENTED_CS", "INVENTED_PASS"):
            self.assertNotIn(leak.encode("utf-8"), all_bytes); self.assertNotIn(leak, res.stdout + res.stderr)

    def test_host_state_absent_reasons_links_and_mid_failure(self) -> None:
        self.write_work("ws-task-a/keep.txt", "keep\n")
        hr, outside = self.tmp / "hs-edge", self.tmp / "hs-outside"; outside.mkdir()
        outside_file = outside / "target.txt"; outside_file.write_text("NO_FOLLOW\n", encoding="utf-8")
        (hr / "etc" / "agent-platform" / "backup.json").mkdir(parents=True)
        os.mkfifo(hr / "etc" / "agent-platform" / "deliver.json")
        self._write_host(hr, "etc/agent-platform/cloud-cost.json", b"a" * (64 * 1024 + 1))
        (hr / "etc" / "agent-platform" / "credit-feed.json").symlink_to(outside_file)
        (hr / "etc" / "host-firewall.d").symlink_to(outside)
        sd = hr / "etc" / "systemd" / "system"; sd.mkdir(parents=True); (sd / "ap-linked.service.d").symlink_to(outside)
        self._write_host(hr, "etc/gitconfig", "[core]\n\tfilemode = true\n")
        self._write_host(hr, "etc/agent-platform/observatory-allow.json", "ok\n")
        self._write_host(hr, "etc/agent-platform/protected-worktrees.json", '{"paths":[]}\n')
        res = self.run_copy(host_root=hr); self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(parse_summary(res.stdout), (4, 0, 0, 0, 0, 0))
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        self.assertEqual((out / "work" / "ws-task-a" / "keep.txt").read_text(encoding="utf-8"), "keep\n")
        absent = dict(line.split(" ", 1) for line in (out / "host-state" / "ABSENT.txt").read_text(encoding="utf-8").splitlines())
        for path, reason in (
            ("etc/agent-platform/backup.json", "not_regular"), ("etc/agent-platform/deliver.json", "not_regular"),
            ("etc/agent-platform/cloud-cost.json", "too_large"), ("etc/agent-platform/credit-feed.json", "symlink"),
            ("etc/agent-platform/backup-academy.json", "absent"), ("etc/host-firewall.d", "symlink"),
            ("etc/systemd/system/ap-linked.service.d", "symlink"), ("rclone.txt", "absent"),
        ): self.assertEqual(absent[f"host-state/{path}"], reason, path)
        self.assertEqual((out / "host-state" / "etc" / "gitconfig").read_text(encoding="utf-8"), "[core]\n\tfilemode = true\n")
        hr2 = self.tmp / "hs-link-parent"; (hr2 / "etc").mkdir(parents=True)
        (hr2 / "etc" / "agent-platform").symlink_to(outside); (outside / "backup.json").write_text('{"ok":1}\n', encoding="utf-8")
        mod = load_script(); items2, absent2 = mod._collect_host_state(hr2)
        self.assertEqual(items2, []); self.assertIn("host-state/etc/agent-platform/backup.json symlink", absent2)
        self.assertIn("host-state/etc/systemd/system absent", absent2)
        # Empty, comment-only, and UTF-8 BOM rclone.conf handling; invalid UTF-8 tested end-to-end as unreadable.
        self.assertEqual(mod._extract_rclone_allowlist(b""), (None, "absent"))
        self.assertEqual(mod._extract_rclone_allowlist(b"# comment only\n\n"), (None, "absent"))
        self.assertEqual(mod._extract_rclone_allowlist(b"\xef\xbb\xbf[bom]\ntype = drive\n"), (b"[bom]\ntype = drive\n", None))
        hr_empty_rc = self.tmp / "hs-empty-rc"; self._write_host(hr_empty_rc, "root/.config/rclone/rclone.conf", "# only comments\n")
        self._write_host(hr_empty_rc, "etc/gitconfig", "[core]\n")
        res_empty = self.run_copy(host_root=hr_empty_rc); self.assertEqual(res_empty.returncode, 0, res_empty.stderr)
        enc_empty = res_empty.stdout.splitlines()[-1].split()[2]
        (self.tmp / "restored.tar.gz").unlink(missing_ok=True)
        out_empty = self.restore(self.remote / "gdrive-lifecycle" / "vps-live-copy-enc" / enc_empty)
        self.assertFalse((out_empty / "host-state" / "rclone.txt").exists())
        abs_empty = dict(line.split(" ", 1) for line in (out_empty / "host-state" / "ABSENT.txt").read_text(encoding="utf-8").splitlines())
        self.assertEqual(abs_empty.get("host-state/rclone.txt"), "absent")
        self.assertEqual(abs_empty.get("host-state/etc/systemd/system"), "absent")
        hr_bad_rc = self.tmp / "hs-bad-rc"; self._write_host(hr_bad_rc, "root/.config/rclone/rclone.conf", b"\xff\xfe")
        res_bad = self.run_copy(host_root=hr_bad_rc); self.assertEqual(res_bad.returncode, 0, res_bad.stderr)
        enc_bad = res_bad.stdout.splitlines()[-1].split()[2]
        (self.tmp / "restored.tar.gz").unlink(missing_ok=True)
        out_bad = self.restore(self.remote / "gdrive-lifecycle" / "vps-live-copy-enc" / enc_bad)
        abs_bad = dict(line.split(" ", 1) for line in (out_bad / "host-state" / "ABSENT.txt").read_text(encoding="utf-8").splitlines())
        self.assertEqual(abs_bad.get("host-state/rclone.txt"), "unreadable")
        real_open = os.open
        def fail_mid(path, flags, *a, **kw):
            name = os.fsdecode(path)
            if name == "gitconfig": raise RuntimeError("mid-failure")
            if name == "observatory-allow.json": raise PermissionError(errno.EACCES, "denied")
            return real_open(path, flags, *a, **kw)
        with mock.patch("os.open", side_effect=fail_mid): items3, absent3 = mod._collect_host_state(hr)
        self.assertIn("host-state/etc/agent-platform/protected-worktrees.json", dict(items3))
        self.assertIn("host-state/etc/gitconfig unreadable", absent3)
        self.assertIn("host-state/etc/agent-platform/observatory-allow.json unreadable", absent3)
        # Non-OSError during directory listing must not drop already-collected files.
        hr_dir = self.tmp / "hs-dir-err"
        self._write_host(hr_dir, "etc/gitconfig", "[core]\n")
        self._write_host(hr_dir, "etc/host-firewall.d/a.nft", "table inet t {}\n")
        self._write_host(hr_dir, "etc/systemd/system/ap-bad.service.d/x.conf", "[Service]\n")
        self._write_host(hr_dir, "etc/systemd/system/ap-good.service.d/y.conf", "[Service]\n")
        self._write_host(hr_dir, "root/.config/rclone/rclone.conf", "[ok]\ntype = local\n")
        real_read_below = mod._read_below
        for fail_parts in (("etc", "host-firewall.d"), ("etc", "systemd", "system"), ("etc", "systemd", "system", "ap-bad.service.d")):
            def fail_list(root, parts, *, is_dir=False, _target=fail_parts):
                if is_dir and parts == _target: raise RuntimeError("list-boom")
                return real_read_below(root, parts, is_dir=is_dir)
            with mock.patch.object(mod, "_read_below", side_effect=fail_list):
                items_d, absent_d = mod._collect_host_state(hr_dir)
            self.assertIn("host-state/etc/gitconfig", dict(items_d), fail_parts)
            self.assertIn("host-state/rclone.txt", dict(items_d), fail_parts)
            self.assertIn(f"host-state/{'/'.join(fail_parts)} unreadable", absent_d)
            if fail_parts == ("etc", "systemd", "system", "ap-bad.service.d"):
                self.assertIn("host-state/etc/systemd/system/ap-good.service.d/y.conf", dict(items_d))
        # Failure in add_bytes inside add_host_state must not abort build_archive.
        real_add_bytes = mod.add_bytes
        def fail_host_add_bytes(tar, arcname, data, mode=0o600):
            if arcname == "host-state/etc/gitconfig": raise tarfile.TarError("add-boom")
            return real_add_bytes(tar, arcname, data, mode=mode)
        tar_add_err = self.tmp / "hs-add-err.tar.gz"
        with mock.patch.object(mod, "add_bytes", side_effect=fail_host_add_bytes):
            _, a_files, _, _, _, _, a_unread = mod.build_archive(self.work, self.repos, tar_add_err, self.tmp, host_root=hr_dir)
        self.assertEqual(a_unread, 0)
        self.assertGreaterEqual(a_files, 2)
        with tarfile.open(tar_add_err, "r:gz") as tf:
            names = set(tf.getnames())
            self.assertIn("work/ws-task-a/keep.txt", names)
            self.assertIn("host-state/rclone.txt", names)
            self.assertNotIn("host-state/etc/gitconfig", names)
            self.assertIn("host-state/etc/gitconfig unreadable", tf.extractfile("host-state/ABSENT.txt").read().decode("utf-8").splitlines())
        # OSError from the archive stream in add_host_state must propagate, not be swallowed.
        def oserr_add_bytes(tar, arcname, data, mode=0o600):
            if arcname == "host-state/etc/gitconfig": raise OSError(errno.ENOSPC, "disk full")
            return real_add_bytes(tar, arcname, data, mode=mode)
        with mock.patch.object(mod, "add_bytes", side_effect=oserr_add_bytes):
            with self.assertRaises(OSError):
                mod.build_archive(self.work, self.repos, self.tmp / "hs-oserr.tar.gz", self.tmp, host_root=hr_dir)

    def test_host_state_filters_student_terms_without_leaking(self) -> None:
        db = make_student_db(self.tmp / "hs-academy.sqlite")
        self.write_work("ws-task-a/keep.txt", "keep\n")
        hr = self.tmp / "hs-terms"
        self._write_host(hr, "etc/agent-platform/가상학생갑.json", "{}\n")
        self._write_host(hr, "etc/agent-platform/observatory-allow.json", '{"note":"SYNTH_ALPHA_01"}\n')
        self._write_host(hr, "etc/gitconfig", "[core]\n\tuser = 9001234\n")
        self._write_host(hr, "etc/host-firewall.d/가상학생갑.nft", "table inet t {}\n")
        self._write_host(hr, "etc/systemd/system/ap-synth-alpha-01.service.d/a.conf", "[Service]\n")
        self._write_host(hr, "etc/systemd/system/ont-ok.service.d/9001234.conf", "[Service]\n")
        self._write_host(hr, "etc/systemd/system/ont-ok.service.d/clean.conf", "[Service]\nEnvironment=OK=1\n")
        self._write_host(hr, "root/.config/rclone/rclone.conf", "[synth-alpha-01]\ntype = local\n")
        res = self.run_copy(academy_db=db, host_root=hr)
        self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        hs = {str(p.relative_to(out)) for p in (out / "host-state").rglob("*") if p.is_file()}
        self.assertIn("host-state/etc/systemd/system/ont-ok.service.d/clean.conf", hs)
        for blocked in (
            "host-state/etc/agent-platform/가상학생갑.json",
            "host-state/etc/agent-platform/observatory-allow.json",
            "host-state/etc/gitconfig",
            "host-state/etc/host-firewall.d/가상학생갑.nft",
            "host-state/etc/systemd/system/ap-synth-alpha-01.service.d/a.conf",
            "host-state/etc/systemd/system/ont-ok.service.d/9001234.conf",
            "host-state/rclone.txt",
        ): self.assertNotIn(blocked, hs, blocked)
        absent_text = (out / "host-state" / "ABSENT.txt").read_text(encoding="utf-8")
        absent_lines = absent_text.splitlines()
        for fixed in ("etc/agent-platform/observatory-allow.json", "etc/gitconfig", "rclone.txt"):
            self.assertIn(f"host-state/{fixed} student_term", absent_lines)
        self.assertIn('"host-state/etc/agent-platform/(name-left-out)" not_listed', absent_lines)
        self.assertIn('"host-state/etc/host-firewall.d/(name-left-out)" student_term', absent_lines)
        self.assertIn('"host-state/etc/systemd/system/(name-left-out)" student_term', absent_lines)
        self.assertIn('"host-state/etc/systemd/system/ont-ok.service.d/(name-left-out)" student_term', absent_lines)
        all_bytes = b"".join(p.read_bytes() for p in (out / "host-state").rglob("*") if p.is_file())
        for leak in ("가상학생갑", "synth-alpha-01", "SYNTH_ALPHA_01", "9001234"):
            self.assertNotIn(leak.encode("utf-8"), all_bytes)
            self.assertNotIn(leak, absent_text + res.stdout + res.stderr)

    def test_host_state_rejects_planted_tokens_and_bad_rclone_without_leaking(self) -> None:
        self.write_work("ws-task-a/keep.txt", "keep\n"); hr = self.tmp / "hs-cred"
        tokens = (
            ("etc/agent-platform/backup.json", "ghp_" + "a1B2c3D4e5F6g7H8i9J0k1L2m3N4o5P6q7R8"),
            ("etc/agent-platform/deliver.json", "sk-ant-api03-INVENTED123456"), ("etc/agent-platform/cloud-cost.json", "AIza" + "A" * 35),
            ("etc/agent-platform/credit-feed.json", "AKIA" + "0123456789ABCDEF"), ("etc/agent-platform/observatory-allow.json", "xoxb-1234567890-abcdef"),
            ("etc/agent-platform/protected-worktrees.json", "tskey-auth-" + "a1b2c3d4e5f6g7h8"), ("etc/agent-platform/backup-recipient.asc", "-----BEGIN PGP PRIVATE KEY BLOCK-----\nAAAA\n"),
            ("etc/agent-platform/backup-academy.json", "GOCSPX-" + "A1b2C3d4E5f6G7h8I9j0K1l2"),
            ("etc/host-firewall.d/xapp.nft", "xapp-1-INVENTED-1234567890"),
            ("etc/host-firewall.d/sklive.nft", "sk_live_" + "0123456789abcdefABCDEF"),
            ("etc/gitconfig", "glpat-" + "a1B2c3D4e5F6g7H8i9J0k1"),
            ("etc/host-firewall.d/ya29.nft", "ya29." + "a1B2c3D4e5F6g7H8i9J0k1"),
            ("etc/host-firewall.d/rtok.nft", "1//" + "a1B2c3D4e5F6g7H8i9J0k1"),
            ("etc/host-firewall.d/ghpat.nft", "github_pat_" + "a1B2c3D4e5F6g7H8i9J0k1L2"),
            ("etc/host-firewall.d/asia.nft", "ASIA" + "0123456789ABCDEF"),
            ("etc/host-firewall.d/skgen.nft", "sk-" + "a1B2c3D4e5F6g7H8i9J0k1"),
        )
        for rel, tok in tokens: self._write_host(hr, rel, tok)
        self._write_host(hr, "var/lib/agent-platform/archive/held-paths.json", '{"held":[]}\n')
        self._write_host(hr, "etc/host-firewall.d/ok.nft", "note = disk-" + "a" * 24 + "\n")
        self._write_host(hr, "etc/host-firewall.d/bad.secret", "x\n")
        self._write_host(hr, "etc/host-firewall.d/secret.nft", "table inet t {}\n")
        self._write_host(hr, "root/.config/rclone/rclone.conf", f"[bad]\ntype = drive\nroot_folder_id = {tokens[0][1]}\n")
        res = self.run_copy(host_root=hr); self.assertEqual(res.returncode, 0, res.stderr)
        out = self.restore(next((self.remote / "gdrive-lifecycle" / "vps-live-copy-enc").iterdir()))
        self.assertEqual((out / "work" / "ws-task-a" / "keep.txt").read_text(encoding="utf-8"), "keep\n")
        self.assertTrue((out / "host-state" / "var" / "lib" / "agent-platform" / "archive" / "held-paths.json").is_file())
        self.assertTrue((out / "host-state" / "etc" / "host-firewall.d" / "ok.nft").is_file())
        absent_text = (out / "host-state" / "ABSENT.txt").read_text(encoding="utf-8")
        absent = dict(line.split(" ", 1) for line in absent_text.splitlines())
        for rel, tok in (*tokens, ("etc/host-firewall.d/bad.secret", ""), ("etc/host-firewall.d/secret.nft", ""), ("rclone.txt", "")):
            self.assertEqual(absent.get(f"host-state/{rel}"), "holds_a_credential", rel)
            self.assertFalse((out / "host-state" / rel).exists(), rel)
            if tok: self.assertNotIn(tok.strip(), absent_text); self.assertNotIn(tok.strip(), res.stdout + res.stderr)
        mod = load_script()
        for bad in (b"[r]\ntype = drive\nroot_folder_id = %(secret)s\n", b"[DEFAULT]\ntype = drive\n", b"[r]\ntype = drive\n  cont\n"):
            self.assertEqual(mod._extract_rclone_allowlist(bad), (None, "holds_a_credential"))
        self.assertEqual(mod._extract_rclone_allowlist(b"[r]\ntype = drive\nnote = 100%raw\n"), (b"[r]\ntype = drive\n", None))

if __name__ == "__main__": unittest.main()
