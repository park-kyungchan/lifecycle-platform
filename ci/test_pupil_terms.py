"""Tests of scripts/ap-pupil-terms, deploy/ap-pupil-terms.{service,timer}, and triage interval."""
from __future__ import annotations

import fcntl
import json
import os
import re
import shutil
import socket
import sqlite3
import stat
import struct
import subprocess
import tempfile
import threading
import time
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts" / "ap-pupil-terms"
DEPLOY = REPO / "deploy"
GIT_ENV = {
    "GIT_AUTHOR_NAME": "t",
    "GIT_AUTHOR_EMAIL": "t@e.invalid",
    "GIT_COMMITTER_NAME": "t",
    "GIT_COMMITTER_EMAIL": "t@e.invalid",
}
CONFINEMENT = (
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

REAL_GIT = shutil.which("git")
assert REAL_GIT is not None


def git(cwd: Path, *args: str) -> str:
    return subprocess.run(
        [REAL_GIT, "-C", str(cwd), *args],
        check=True,
        capture_output=True,
        text=True,
        env={**os.environ, **GIT_ENV},
    ).stdout.strip()


def make_store(
    path: Path,
    heads: list[tuple[str, str, dict]] = (),
    history: list[tuple[str, str, dict]] = (),
) -> Path:
    if path.exists():
        path.unlink()
    con = sqlite3.connect(path)
    con.execute("CREATE TABLE heads (type TEXT, key TEXT, fields TEXT)")
    con.execute("CREATE TABLE history (type TEXT, key TEXT, fields TEXT)")
    for row_type, key, fields in heads:
        con.execute(
            "INSERT INTO heads VALUES (?, ?, ?)",
            (row_type, key, json.dumps(fields, ensure_ascii=False)),
        )
    for row_type, key, fields in history:
        con.execute(
            "INSERT INTO history VALUES (?, ?, ?)",
            (row_type, key, json.dumps(fields, ensure_ascii=False)),
        )
    con.commit()
    con.close()
    return path


def make_clone(
    parent: Path,
    name: str,
    files: dict[str, bytes],
    *,
    with_origin_main: bool = True,
    branch_only_files: dict[str, bytes] | None = None,
) -> Path:
    repo = parent / name
    repo.mkdir(parents=True, exist_ok=True)
    git(repo, "init", "-b", "main")
    for rel, body in files.items():
        p = repo / rel
        p.parent.mkdir(parents=True, exist_ok=True)
        p.write_bytes(body)
    git(repo, "add", ".")
    git(repo, "commit", "-m", "init")
    if with_origin_main:
        git(repo, "update-ref", "refs/remotes/origin/main", "HEAD")
    if branch_only_files:
        git(repo, "checkout", "-b", "unmerged")
        for rel, body in branch_only_files.items():
            p = repo / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_bytes(body)
        git(repo, "add", ".")
        git(repo, "commit", "-m", "branch")
    return repo


def roster_terms(path: Path) -> set[str]:
    data = json.loads(path.read_text(encoding="utf-8"))
    out: set[str] = set()
    for obj in data:
        for k in ("student_name", "student_id"):
            v = obj.get(k)
            if isinstance(v, str) and len(v) >= 2:
                out.add(v)
    return out


def _pg_msg(tag: bytes, body: bytes) -> bytes:
    return tag + struct.pack("!i", len(body) + 4) + body


def _recv_exact(conn: socket.socket, n: int) -> bytes:
    buf = bytearray()
    while len(buf) < n:
        chunk = conn.recv(n - len(buf))
        if not chunk:
            raise EOFError("closed")
        buf.extend(chunk)
    return bytes(buf)


class FakePgUnixServer:
    """Minimal PostgreSQL v3 Unix-socket server for peer-auth tests."""

    def __init__(
        self,
        sock_dir: Path,
        port: int,
        *,
        rows: list[tuple[str, str]] = (),
        error_code: str | None = None,
        cut_after_rows: int | None = None,
        on_query=None,
    ) -> None:
        self.sock_dir = sock_dir
        self.port = port
        self.sock_path = sock_dir / f".s.PGSQL.{port}"
        self.rows = list(rows)
        self.error_code = error_code
        self.cut_after_rows = cut_after_rows
        self.on_query = on_query
        self.queries: list[str] = []
        self._stop = threading.Event()
        self._srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        self._srv.bind(str(self.sock_path))
        self._srv.listen(4)
        self._srv.settimeout(0.1)
        self._thread = threading.Thread(target=self._serve, daemon=True)

    def __enter__(self) -> FakePgUnixServer:
        self._thread.start()
        return self

    def __exit__(self, *_: object) -> None:
        self._stop.set()
        self._thread.join(timeout=2.0)
        self._srv.close()
        self.sock_path.unlink(missing_ok=True)

    def _serve(self) -> None:
        while not self._stop.is_set():
            try:
                conn, _ = self._srv.accept()
            except socket.timeout:
                continue
            except OSError:
                return
            with conn:
                conn.settimeout(2.0)
                try:
                    self._handle(conn)
                except (OSError, EOFError, struct.error):
                    pass

    def _handle(self, conn: socket.socket) -> None:
        (length,) = struct.unpack("!i", _recv_exact(conn, 4))
        _recv_exact(conn, length - 4)
        conn.sendall(_pg_msg(b"R", struct.pack("!i", 0)))
        conn.sendall(_pg_msg(b"Z", b"I"))
        while True:
            tag = _recv_exact(conn, 1)
            (qlen,) = struct.unpack("!i", _recv_exact(conn, 4))
            body = _recv_exact(conn, qlen - 4)
            if tag == b"X":
                return
            if tag == b"Q":
                sql = body.rstrip(b"\0").decode("utf-8", "replace")
                self.queries.append(sql)
                if self.on_query is not None:
                    self.on_query(sql)
                if self.error_code is not None:
                    err = (
                        b"SERROR\0C"
                        + self.error_code.encode("ascii")
                        + b"\0Msecret-row-must-not-leak\0\0"
                    )
                    conn.sendall(_pg_msg(b"E", err))
                    conn.sendall(_pg_msg(b"Z", b"I"))
                    continue
                for idx, row in enumerate(self.rows):
                    if self.cut_after_rows is not None and idx >= self.cut_after_rows:
                        return
                    payload = bytearray(struct.pack("!h", len(row)))
                    for val in row:
                        if val is None:
                            payload.extend(struct.pack("!i", -1))
                        else:
                            enc = val.encode("utf-8")
                            payload.extend(struct.pack("!i", len(enc)))
                            payload.extend(enc)
                    conn.sendall(_pg_msg(b"D", bytes(payload)))
                if self.cut_after_rows is not None and len(self.rows) >= self.cut_after_rows:
                    return
                conn.sendall(_pg_msg(b"C", b"SELECT 1\0"))
                conn.sendall(_pg_msg(b"Z", b"I"))


def make_pg_marker(
    sock_dir: Path,
    port: int = 5432,
    *,
    domains: list[dict[str, str]] | None = None,
) -> bytes:
    return json.dumps(
        {
            "backend": "postgresql",
            "socket_dir": str(sock_dir),
            "port": port,
            "database": "academy",
            "user": "academy_engine",
            "domains": (
                [{"name": "academy_memory", "pg_schema": "academy_memory"}]
                if domains is None
                else domains
            ),
        }
    ).encode("utf-8")


class PupilTermsTest(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="pupil-terms-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.db = self.tmp / "academy_memory.sqlite"
        self.old_dir = self.tmp / "old"
        self.old_dir.mkdir()
        self.private_dir = self.tmp / "private"
        self.target = self.private_dir / "pupil-terms" / "roster.json"
        self.platforms = self.tmp / "platforms"
        self.platforms.mkdir()
        self.extra = self.tmp / "reference-docs"

    def default_store(self) -> Path:
        return make_store(
            self.db,
            heads=[
                (
                    "student",
                    "zelda-quill",
                    {
                        "name": {"kind": "text", "value": "Zelda Quillfeather"},
                        "slug": {"kind": "text", "value": "zelda-quill"},
                        "student_id": {"kind": "text", "value": "QX7741"},
                    },
                ),
                (
                    "student",
                    "test",
                    {
                        "name": "student",
                        "slug": "demo",
                        "student_id": "12345",
                    },
                ),
                (
                    "lesson",
                    "ignored-lesson",
                    {"name": "Not A Pupil", "student_id": "LP9999"},
                ),
            ],
            history=[
                (
                    "student",
                    "bram-thistle",
                    {
                        "name": "Bramwell Thistle",
                        "slug": "bram-thistle",
                        "student_id": "ZZ8832",
                    },
                ),
            ],
        )

    def run_script(
        self,
        *,
        db: Path | None = None,
        old_glob: str | None = None,
        target: Path | None = None,
        platforms: str | None = None,
        extra: str | None = "",
        second_names: Path | None = None,
        lms_cache: Path | None = None,
        env: dict[str, str] | None = None,
    ) -> subprocess.CompletedProcess[str]:
        cmd = [
            "python3",
            "-I",
            "-B",
            str(SCRIPT),
            "--academy-db",
            str(self.db if db is None else db),
            "--old-glob",
            str(self.old_dir / "students-*.json") if old_glob is None else old_glob,
            "--target",
            str(self.target if target is None else target),
            "--platforms-dir",
            str(self.platforms) if platforms is None else platforms,
            "--extra-repo",
            "" if extra is None else extra,
            "--second-names",
            str(self.tmp / "absent-second-names.json")
            if second_names is None
            else str(second_names),
            "--lms-cache",
            "" if lms_cache is None else str(lms_cache),
        ]
        return subprocess.run(
            cmd,
            capture_output=True,
            text=True,
            env={**os.environ, **(env or {})},
        )

    def test_builds_roster_with_departed_pupils_old_files_variants_and_modes(self) -> None:
        self.default_store()
        (self.old_dir / "students-a.json").write_text(
            json.dumps(
                [
                    {"student_name": "Cressida Vane", "student_id": "VN4420"},
                    {"student_name": "example"},
                ]
            ),
            encoding="utf-8",
        )
        (self.old_dir / "students-b.json").write_text(
            json.dumps([{"student_name": "Orin_Dale"}]), encoding="utf-8"
        )

        res = self.run_script()
        self.assertEqual(res.returncode, 0, res.stderr)
        lines = res.stdout.splitlines()
        self.assertEqual(len(lines), 1)
        summary = json.loads(lines[0])
        self.assertTrue(summary["written"])
        self.assertEqual(summary["pupils"], 4)
        self.assertEqual(summary["repos"], [])

        # Modes: private 0700, pupil-terms 0700, roster.json 0600
        self.assertEqual(stat.S_IMODE(os.lstat(self.private_dir).st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(os.lstat(self.target.parent).st_mode), 0o700)
        self.assertEqual(stat.S_IMODE(os.lstat(self.target).st_mode), 0o600)

        data = json.loads(self.target.read_text(encoding="utf-8"))
        self.assertIsInstance(data, list)
        self.assertIn(
            {"student_name": "Zelda Quillfeather", "student_id": "QX7741"}, data
        )
        self.assertIn(
            {"student_name": "Bramwell Thistle", "student_id": "ZZ8832"}, data
        )
        self.assertIn({"student_name": "Cressida Vane", "student_id": "VN4420"}, data)
        # Slugs are standalone objects with student_name, plus _ / - variants.
        self.assertIn({"student_name": "zelda-quill"}, data)
        self.assertIn({"student_name": "zelda_quill"}, data)
        self.assertIn({"student_name": "bram-thistle"}, data)
        self.assertIn({"student_name": "bram_thistle"}, data)
        self.assertIn({"student_name": "Orin_Dale"}, data)
        self.assertIn({"student_name": "Orin-Dale"}, data)

        terms = roster_terms(self.target)
        for excluded in (
            "test",
            "student",
            "example",
            "demo",
            "12345",
            "Not A Pupil",
            "LP9999",
        ):
            self.assertNotIn(excluded, terms)
        self.assertEqual(summary["terms"], len(terms))

        # Never leak any term, slug or path in output.
        for leak in (
            "Zelda Quillfeather",
            "QX7741",
            "Bramwell Thistle",
            "ZZ8832",
            "zelda-quill",
            "zelda_quill",
            "bram-thistle",
            "bram_thistle",
            "Cressida Vane",
            "VN4420",
            "Orin_Dale",
            str(self.tmp),
            "roster.json",
        ):
            self.assertNotIn(leak, res.stdout + res.stderr)

        # Unchanged content is not written again.
        before = os.stat(self.target)
        time.sleep(0.02)
        res2 = self.run_script()
        self.assertEqual(res2.returncode, 0, res2.stderr)
        summary2 = json.loads(res2.stdout)
        self.assertFalse(summary2["written"])
        after = os.stat(self.target)
        self.assertEqual((before.st_ino, before.st_mtime_ns), (after.st_ino, after.st_mtime_ns))

    def test_refusals_leave_existing_roster_untouched(self) -> None:
        self.default_store()
        self.assertEqual(self.run_script().returncode, 0)
        original = self.target.read_bytes()

        # 1. Missing store
        missing = self.tmp / "missing.sqlite"
        r = self.run_script(db=missing)
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # 2. Corrupt store
        corrupt = self.tmp / "corrupt.sqlite"
        corrupt.write_bytes(b"not sqlite")
        r = self.run_script(db=corrupt)
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # 3. Symlink store
        link = self.tmp / "link.sqlite"
        link.symlink_to(self.db)
        r = self.run_script(db=link)
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # 4. Empty store (no student rows)
        empty = make_store(self.tmp / "empty.sqlite")
        r = self.run_script(db=empty)
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_empty", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # 5. Store with only placeholder terms
        placeholders = make_store(
            self.tmp / "placeholders.sqlite",
            heads=[("student", "test", {"name": "student", "slug": "demo"})],
        )
        r = self.run_script(db=placeholders)
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_empty", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # 6. Dropped term (Bramwell Thistle removed from store)
        dropped = make_store(
            self.tmp / "dropped.sqlite",
            heads=[
                (
                    "student",
                    "zelda-quill",
                    {
                        "name": "Zelda Quillfeather",
                        "slug": "zelda-quill",
                        "student_id": "QX7741",
                    },
                )
            ],
        )
        r = self.run_script(db=dropped)
        self.assertEqual(r.returncode, 1)
        self.assertIn("terms_dropped", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        self.assertNotIn("Bramwell", r.stderr)
        self.assertNotIn("ZZ8832", r.stderr)

        # 7. Old file present and unreadable (invalid JSON)
        bad_old = self.old_dir / "students-bad.json"
        bad_old.write_text("{not json", encoding="utf-8")
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("old_file_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        bad_old.unlink()

        # 8. Old file present as symlink
        good_old = self.tmp / "real-old.json"
        good_old.write_text("[]", encoding="utf-8")
        link_old = self.old_dir / "students-link.json"
        link_old.symlink_to(good_old)
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("old_file_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        link_old.unlink()

        # 9. Old file present as non-list JSON
        bad_shape = self.old_dir / "students-obj.json"
        bad_shape.write_text('{"student_name": "Zelda Quillfeather"}', encoding="utf-8")
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("old_file_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        bad_shape.unlink()

    def test_two_concurrent_runs_serialize_under_lock(self) -> None:
        self.default_store()
        self.target.parent.mkdir(parents=True, mode=0o700)
        lock_file = self.target.parent / ".lock"
        fd = os.open(lock_file, os.O_CREAT | os.O_WRONLY, 0o600)
        fcntl.flock(fd, fcntl.LOCK_EX)

        results: list[subprocess.CompletedProcess[str]] = []
        lock = threading.Lock()

        def worker() -> None:
            r = self.run_script()
            with lock:
                results.append(r)

        t1 = threading.Thread(target=worker)
        t2 = threading.Thread(target=worker)
        t1.start()
        t2.start()
        time.sleep(0.15)
        fcntl.flock(fd, fcntl.LOCK_UN)
        os.close(fd)
        t1.join(timeout=10)
        t2.join(timeout=10)

        self.assertEqual(len(results), 2)
        for r in results:
            self.assertEqual(r.returncode, 0, r.stderr)
        written_flags = sorted(json.loads(r.stdout)["written"] for r in results)
        self.assertEqual(written_flags, [False, True])
        self.assertEqual(stat.S_IMODE(os.lstat(self.target).st_mode), 0o600)
        leftovers = [
            p.name
            for p in self.target.parent.iterdir()
            if p.name.startswith((".roster.", ".terms."))
        ]
        self.assertEqual(leftovers, [])

    def test_scans_repos_without_leaking_terms_in_output_or_argv(self) -> None:
        self.default_store()
        make_clone(
            self.platforms,
            "repo-hit",
            {
                "a:b.txt": b"note for Zelda Quillfeather\nplain\n",
                "sub/notes.md": b"id QX7741\nplain\nslug zelda_quill here\n",
                "blob.bin": b"\x00\x01QX7741\x00\x02",
            },
        )
        make_clone(
            self.platforms,
            "repo-clean",
            {"readme.md": b"nothing private here\n"},
            branch_only_files={"draft.md": b"Zelda Quillfeather\n"},
        )
        make_clone(
            self.platforms,
            "repo-no-origin",
            {"notes.txt": b"QX7741\n"},
            with_origin_main=False,
        )
        make_clone(
            self.tmp,
            "reference-docs",
            {"doc.md": b"reference material\n"},
        )

        bin_dir = self.tmp / "bin"
        bin_dir.mkdir()
        argv_log = self.tmp / "git-argv.jsonl"
        wrapper = bin_dir / "git"
        wrapper.write_text(
            f"""#!/usr/bin/env python3
import json, os, stat, sys
log = {str(argv_log)!r}
mode = None
pat_path = None
for idx, arg in enumerate(sys.argv):
    if arg == "-f" and idx + 1 < len(sys.argv):
        pat_path = sys.argv[idx + 1]
        try:
            mode = stat.S_IMODE(os.lstat(pat_path).st_mode)
        except OSError:
            mode = -1
with open(log, "a", encoding="utf-8") as fh:
    fh.write(json.dumps({{"argv": sys.argv[1:], "pat_path": pat_path, "pat_mode": mode}}) + "\\n")
os.execv({REAL_GIT!r}, [{REAL_GIT!r}, *sys.argv[1:]])
""",
            encoding="utf-8",
        )
        wrapper.chmod(0o755)

        res = self.run_script(
            extra=str(self.extra),
            env={"PATH": f"{bin_dir}:{os.environ['PATH']}"},
        )
        self.assertEqual(res.returncode, 1)
        self.assertEqual(len(res.stdout.splitlines()), 1)
        summary = json.loads(res.stdout)
        by_name = {r["name"]: r for r in summary["repos"]}
        self.assertEqual(
            by_name["repo-hit"],
            {"name": "repo-hit", "status": "ok", "files": 3, "lines": 4},
        )
        self.assertEqual(
            by_name["repo-clean"],
            {"name": "repo-clean", "status": "ok", "files": 0, "lines": 0},
        )
        self.assertEqual(
            by_name["repo-no-origin"],
            {"name": "repo-no-origin", "status": "no_origin_main", "files": 0, "lines": 0},
        )
        self.assertEqual(
            by_name["reference-docs"],
            {"name": "reference-docs", "status": "ok", "files": 0, "lines": 0},
        )

        # No term, slug, id, or path in stdout/stderr.
        combined = res.stdout + res.stderr
        for leak in (
            "Zelda Quillfeather",
            "QX7741",
            "Bramwell Thistle",
            "ZZ8832",
            "zelda-quill",
            "zelda_quill",
            "bram-thistle",
            "bram_thistle",
            str(self.tmp),
            "a:b.txt",
            "sub/notes.md",
        ):
            self.assertNotIn(leak, combined)

        # No term in any git child argv; pattern file was 0600 and removed.
        calls = [json.loads(line) for line in argv_log.read_text(encoding="utf-8").splitlines()]
        grep_calls = [c for c in calls if "grep" in c["argv"]]
        self.assertTrue(grep_calls)
        for call in calls:
            joined = " ".join(call["argv"])
            for secret in (
                "Zelda Quillfeather",
                "QX7741",
                "Bramwell Thistle",
                "ZZ8832",
                "zelda-quill",
                "zelda_quill",
                "bram-thistle",
                "bram_thistle",
            ):
                self.assertNotIn(secret, joined)
        for gc in grep_calls:
            self.assertIn("-a", gc["argv"])
            self.assertNotIn("-I", gc["argv"])
            self.assertIn("-F", gc["argv"])
            self.assertEqual(gc["pat_mode"], 0o600)
            self.assertFalse(os.path.exists(gc["pat_path"]))

        # Remove hit repo -> exit 0 and still no leftover temp file.
        shutil.rmtree(self.platforms / "repo-hit")
        res_clean = self.run_script(extra=str(self.extra))
        self.assertEqual(res_clean.returncode, 0, res_clean.stderr)
        leftovers = [
            p.name for p in self.target.parent.iterdir() if p.name.startswith(".terms.")
        ]
        self.assertEqual(leftovers, [])

    def test_systemd_units_and_triage_interval(self) -> None:
        svc = (DEPLOY / "ap-pupil-terms.service").read_text(encoding="utf-8").splitlines()
        tmr = (DEPLOY / "ap-pupil-terms.timer").read_text(encoding="utf-8").splitlines()
        triage_tmr = (
            (DEPLOY / "ap-record-triage.timer").read_text(encoding="utf-8").splitlines()
        )
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pupil-terms",
            svc,
        )
        for line in CONFINEMENT:
            self.assertIn(line, svc)
        self.assertIn("ReadWritePaths=-/var/lib/agent-platform/private", svc)
        # The LMS cache is another account's 0600 file: root reads it, and nothing hides it.
        for word in ("User=", "DynamicUser=", "CapabilityBoundingSet=", "InaccessiblePaths=", "TemporaryFileSystem="):
            self.assertFalse(any(l.startswith(word) for l in svc), word)
        self.assertIn("Nice=19", svc)
        self.assertIn("IOSchedulingClass=idle", svc)
        self.assertIn("CPUQuota=15%", svc)
        self.assertIn("UMask=0077", svc)
        self.assertFalse(any(l.startswith("Environment=ONT_ROLE=") for l in svc))

        self.assertIn("OnActiveSec=2min", tmr)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("WantedBy=timers.target", tmr)
        cal = [l for l in tmr if l.startswith("OnCalendar=*-*-* ")]
        self.assertEqual(len(cal), 1)
        m = re.search(r"(\d{2}):(\d{2}):\d{2} UTC$", cal[0])
        self.assertIsNotNone(m)
        minutes = int(m.group(1)) * 60 + int(m.group(2))
        self.assertFalse(
            3 * 60 <= minutes <= 4 * 60 + 30,
            f"ap-pupil-terms.timer overlaps nightly copy window: {cal[0]}",
        )

        self.assertIn("OnUnitActiveSec=1h", triage_tmr)

    def test_store_moved_marker_checks_before_open_and_after_read(self) -> None:
        self.default_store()
        self.assertEqual(self.run_script().returncode, 0)
        original = self.target.read_bytes()
        marker = self.db.parent / "backend.json"

        # Exactly {"backend":"sqlite"} (with whitespace) is allowed.
        marker.write_text('{\n  "backend": "sqlite"\n}\n', encoding="utf-8")
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        marker.unlink()

        # Valid postgresql marker whose socket does not exist reports store_unreadable.
        no_sock_dir = self.tmp / "no-pg-socket"
        no_sock_dir.mkdir()
        marker.write_bytes(
            json.dumps(
                {
                    "backend": "postgresql",
                    "socket_dir": str(no_sock_dir),
                    "port": 5432,
                    "database": "academy",
                    "user": "academy_engine",
                    "domains": [
                        {"name": "academy_memory", "pg_schema": "academy_memory"}
                    ],
                }
            ).encode("utf-8")
        )
        r = self.run_script()
        self.assertEqual(r.returncode, 1, "postgresql")
        self.assertIn("store_unreadable", r.stderr, "postgresql")
        self.assertEqual(self.target.read_bytes(), original, "postgresql")
        marker.unlink()

        bad_markers: list[tuple[str, bytes]] = [
            ("other_backend", b'{"backend":"mysql"}'),
            ("broken_json", b"{not json"),
            ("empty_file", b""),
            ("extra_member", b'{"backend":"sqlite","extra":1}'),
            ("duplicate_member", b'{"backend":"sqlite","backend":"sqlite"}'),
            ("non_object", b'["sqlite"]'),
            ("invalid_utf8", b"\xff\xfe"),
            ("oversized", b'{"backend":"sqlite"}' + b" " * 4096),
        ]
        for label, content in bad_markers:
            with self.subTest(marker=label):
                marker.write_bytes(content)
                r = self.run_script()
                self.assertEqual(r.returncode, 1, label)
                self.assertIn("store_moved", r.stderr, label)
                self.assertEqual(self.target.read_bytes(), original, label)
                marker.unlink()

        # Symbolic link to valid sqlite marker.
        real_marker = self.tmp / "real-backend.json"
        real_marker.write_text('{"backend":"sqlite"}', encoding="utf-8")
        marker.symlink_to(real_marker)
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_moved", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        marker.unlink()

        # Dangling symbolic link.
        marker.symlink_to(self.tmp / "does-not-exist.json")
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_moved", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        marker.unlink()

        # Non-regular file (directory).
        marker.mkdir()
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_moved", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        marker.rmdir()

        # Unreadable regular file (inject EACCES on open so it works under uid 0 / single-uid ns).
        marker.write_text('{"backend":"sqlite"}', encoding="utf-8")
        driver_unreadable = f"""
import errno, importlib.machinery, importlib.util, os, sys
loader = importlib.machinery.SourceFileLoader("ap_pupil_terms", {str(SCRIPT)!r})
spec = importlib.util.spec_from_loader(loader.name, loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
real_open = os.open
target_marker = {str(marker)!r}
def deny_marker(path, *a, **kw):
    if os.fspath(path) == target_marker:
        raise PermissionError(errno.EACCES, "Permission denied", target_marker)
    return real_open(path, *a, **kw)
mod.os.open = deny_marker
sys.argv = [
    {str(SCRIPT)!r},
    "--academy-db", {str(self.db)!r},
    "--old-glob", {str(self.old_dir / "students-*.json")!r},
    "--target", {str(self.target)!r},
    "--platforms-dir", {str(self.platforms)!r},
    "--extra-repo", "",
    "--second-names", "",
    "--lms-cache", "",
]
mod.main()
"""
        r = subprocess.run(
            ["python3", "-I", "-B", "-c", driver_unreadable],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_moved", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)
        marker.unlink()

        # Marker created after the store is opened/read, before anything is written.
        # Uses an in-process wrapper around sqlite3.connect.close so the first check passes.
        new_student_db = make_store(
            self.tmp / "new-student.sqlite",
            heads=[
                (
                    "student",
                    "zelda-quill",
                    {
                        "name": "Zelda Quillfeather",
                        "slug": "zelda-quill",
                        "student_id": "QX7741",
                    },
                ),
                (
                    "student",
                    "bram-thistle",
                    {
                        "name": "Bramwell Thistle",
                        "slug": "bram-thistle",
                        "student_id": "ZZ8832",
                    },
                ),
                (
                    "student",
                    "maren-flint",
                    {
                        "name": "Maren Flint",
                        "slug": "maren-flint",
                        "student_id": "MF3310",
                    },
                ),
            ],
        )
        driver = f"""
import importlib.machinery, importlib.util, sqlite3, sys
loader = importlib.machinery.SourceFileLoader("ap_pupil_terms", {str(SCRIPT)!r})
spec = importlib.util.spec_from_loader(loader.name, loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
real_connect = sqlite3.connect
marker = {str(new_student_db.parent / "backend.json")!r}
class ConnProxy:
    def __init__(self, conn):
        self._conn = conn
    def execute(self, *a, **kw):
        return self._conn.execute(*a, **kw)
    def close(self):
        self._conn.close()
        with open(marker, "w", encoding="utf-8") as fh:
            fh.write('{{"backend":"postgresql"}}')
sqlite3.connect = lambda *a, **kw: ConnProxy(real_connect(*a, **kw))
sys.argv = [
    {str(SCRIPT)!r},
    "--academy-db", {str(new_student_db)!r},
    "--old-glob", {str(self.old_dir / "students-*.json")!r},
    "--target", {str(self.target)!r},
    "--platforms-dir", {str(self.platforms)!r},
    "--extra-repo", "",
    "--second-names", "",
    "--lms-cache", "",
]
mod.main()
"""
        r = subprocess.run(
            ["python3", "-I", "-B", "-c", driver],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_moved", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # Also check that a marker created after load_store returns (before write) refuses.
        (new_student_db.parent / "backend.json").unlink()
        driver2 = f"""
import importlib.machinery, importlib.util, sys
loader = importlib.machinery.SourceFileLoader("ap_pupil_terms", {str(SCRIPT)!r})
spec = importlib.util.spec_from_loader(loader.name, loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
real_load_old = mod.load_old_files
marker = {str(new_student_db.parent / "backend.json")!r}
def hooked_old(pattern):
    with open(marker, "w", encoding="utf-8") as fh:
        fh.write('{{"backend":"postgresql"}}')
    return real_load_old(pattern)
mod.load_old_files = hooked_old
sys.argv = [
    {str(SCRIPT)!r},
    "--academy-db", {str(new_student_db)!r},
    "--old-glob", {str(self.old_dir / "students-*.json")!r},
    "--target", {str(self.target)!r},
    "--platforms-dir", {str(self.platforms)!r},
    "--extra-repo", "",
    "--second-names", "",
    "--lms-cache", "",
]
mod.main()
"""
        r = subprocess.run(
            ["python3", "-I", "-B", "-c", driver2],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_moved", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

    def test_retired_repo_counted_without_failing(self) -> None:
        self.default_store()
        # With a hit.
        retired = make_clone(
            self.platforms,
            "education-dc-gang-a",
            {"notes.txt": b"Zelda Quillfeather\nQX7741\n"},
        )
        res = self.run_script()
        self.assertEqual(res.returncode, 0, res.stderr)
        by_name = {r["name"]: r for r in json.loads(res.stdout)["repos"]}
        self.assertEqual(
            by_name["education-dc-gang-a"],
            {"name": "education-dc-gang-a", "status": "retired", "files": 1, "lines": 2},
        )

        # Without a hit.
        shutil.rmtree(retired)
        make_clone(
            self.platforms,
            "education-dc-gang-a",
            {"notes.txt": b"nothing here\n"},
        )
        res2 = self.run_script()
        self.assertEqual(res2.returncode, 0, res2.stderr)
        by_name2 = {r["name"]: r for r in json.loads(res2.stdout)["repos"]}
        self.assertEqual(
            by_name2["education-dc-gang-a"],
            {"name": "education-dc-gang-a", "status": "retired", "files": 0, "lines": 0},
        )

    def test_rev_parse_error_platforms_dir_and_extra_repo(self) -> None:
        self.default_store()

        # 1. Non-1 failure of git rev-parse is status "error" and exit 1.
        make_clone(self.platforms, "repo-bad-rev", {"readme.md": b"plain\n"})
        bin_dir = self.tmp / "bin-rev"
        bin_dir.mkdir()
        wrapper = bin_dir / "git"
        wrapper.write_text(
            f"""#!/usr/bin/env python3
import os, sys
if "rev-parse" in sys.argv:
    sys.exit(128)
os.execv({REAL_GIT!r}, [{REAL_GIT!r}, *sys.argv[1:]])
""",
            encoding="utf-8",
        )
        wrapper.chmod(0o755)
        r = self.run_script(env={"PATH": f"{bin_dir}:{os.environ['PATH']}"})
        self.assertEqual(r.returncode, 1)
        by_name = {x["name"]: x for x in json.loads(r.stdout)["repos"]}
        self.assertEqual(
            by_name["repo-bad-rev"],
            {"name": "repo-bad-rev", "status": "error", "files": 0, "lines": 0},
        )
        shutil.rmtree(self.platforms / "repo-bad-rev")

        # 2. Missing platforms directory ends with scan_failed (after writing roster).
        missing_platforms = self.tmp / "no-such-platforms"
        r = self.run_script(platforms=str(missing_platforms))
        self.assertEqual(r.returncode, 1)
        self.assertIn("scan_failed", r.stderr)
        self.assertTrue(self.target.exists())

        # 3. Platforms directory that is a regular file ends with scan_failed.
        file_platforms = self.tmp / "platforms-file"
        file_platforms.write_text("nope", encoding="utf-8")
        r = self.run_script(platforms=str(file_platforms))
        self.assertEqual(r.returncode, 1)
        self.assertIn("scan_failed", r.stderr)

        # 4. Platforms directory that cannot be listed ends with scan_failed
        # (inject EACCES on scandir so it works under uid 0 / single-uid ns).
        driver_scandir = f"""
import errno, importlib.machinery, importlib.util, os, sys
loader = importlib.machinery.SourceFileLoader("ap_pupil_terms", {str(SCRIPT)!r})
spec = importlib.util.spec_from_loader(loader.name, loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
real_scandir = os.scandir
blocked = {str(self.platforms)!r}
def deny_scandir(path="."):
    if os.fspath(path) == blocked:
        raise PermissionError(errno.EACCES, "Permission denied", blocked)
    return real_scandir(path)
mod.os.scandir = deny_scandir
sys.argv = [
    {str(SCRIPT)!r},
    "--academy-db", {str(self.db)!r},
    "--old-glob", {str(self.old_dir / "students-*.json")!r},
    "--target", {str(self.target)!r},
    "--platforms-dir", blocked,
    "--extra-repo", "",
    "--second-names", "",
    "--lms-cache", "",
]
mod.main()
"""
        r = subprocess.run(
            ["python3", "-I", "-B", "-c", driver_scandir],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r.returncode, 1)
        self.assertIn("scan_failed", r.stderr)

        # 5. --extra-repo that is missing or not a clone is status "error" and exit 1.
        not_a_clone = self.tmp / "plain-dir"
        not_a_clone.mkdir()
        for bad_extra in (self.tmp / "missing-extra", not_a_clone):
            with self.subTest(extra=bad_extra.name):
                r = self.run_script(extra=str(bad_extra))
                self.assertEqual(r.returncode, 1)
                by_name = {x["name"]: x for x in json.loads(r.stdout)["repos"]}
                self.assertEqual(
                    by_name[bad_extra.name],
                    {"name": bad_extra.name, "status": "error", "files": 0, "lines": 0},
                )

    def test_legacy_file_id_min_length_six(self) -> None:
        self.default_store()
        (self.old_dir / "students-ids.json").write_text(
            json.dumps(
                [
                    {"student_name": "Cressida Vane", "student_id": "12345"},
                    {"student_name": "Orin Dale", "student_id": "OD6789"},
                    {"student_id": "98765"},
                ]
            ),
            encoding="utf-8",
        )
        res = self.run_script()
        self.assertEqual(res.returncode, 0, res.stderr)
        data = json.loads(self.target.read_text(encoding="utf-8"))
        terms = roster_terms(self.target)
        self.assertIn("Cressida Vane", terms)
        self.assertNotIn("12345", terms)
        self.assertNotIn("98765", terms)
        self.assertIn({"student_name": "Orin Dale", "student_id": "OD6789"}, data)

    def test_second_names_builds_keeps_and_handles_absent_source(self) -> None:
        self.default_store()
        second_src = self.tmp / "names.json"
        second_roster = self.target.parent / "roster-studio.json"

        # 1. Absent without an existing roster-studio.json.
        r_absent = self.run_script(second_names=second_src)
        self.assertEqual(r_absent.returncode, 0, r_absent.stderr)
        s_absent = json.loads(r_absent.stdout)
        self.assertEqual(s_absent["second_terms"], 0)
        self.assertFalse(second_roster.exists())

        # 2. Present: names as student_name, digits/spaces/hyphens as student_id (with and without hyphens).
        second_src.write_text(
            json.dumps(
                [
                    "  가상둘째  ",
                    "Qexel Vorn",
                    "999-0000-0123",
                    "000 0000 0456",
                    "가상떠남",
                    "  x ",
                    "test",
                    "example",
                ],
                ensure_ascii=False,
            ),
            encoding="utf-8",
        )
        r_present = self.run_script(second_names=second_src)
        self.assertEqual(r_present.returncode, 0, r_present.stderr)
        self.assertEqual(len(r_present.stdout.splitlines()), 1)
        s_present = json.loads(r_present.stdout)
        self.assertTrue(second_roster.is_file())
        self.assertEqual(stat.S_IMODE(os.lstat(second_roster).st_mode), 0o600)

        data = json.loads(second_roster.read_text(encoding="utf-8"))
        self.assertIn({"student_name": "가상둘째"}, data)
        self.assertIn({"student_name": "Qexel Vorn"}, data)
        self.assertIn({"student_name": "가상떠남"}, data)
        self.assertIn({"student_id": "999-0000-0123"}, data)
        self.assertIn({"student_id": "99900000123"}, data)
        self.assertIn({"student_id": "000 0000 0456"}, data)

        terms2 = roster_terms(second_roster)
        for excluded in ("x", "test", "example"):
            self.assertNotIn(excluded, terms2)
        self.assertEqual(s_present["second_terms"], len(terms2))
        self.assertEqual(s_present["terms"], len(roster_terms(self.target)))

        for leak in (
            "가상둘째",
            "Qexel Vorn",
            "999-0000-0123",
            "99900000123",
            "000 0000 0456",
            "가상떠남",
            "roster-studio.json",
            str(self.tmp),
        ):
            self.assertNotIn(leak, r_present.stdout + r_present.stderr)

        # Unchanged second source leaves roster-studio.json untouched.
        before = os.stat(second_roster)
        time.sleep(0.02)
        r_same = self.run_script(second_names=second_src)
        self.assertEqual(r_same.returncode, 0, r_same.stderr)
        after = os.stat(second_roster)
        self.assertEqual((before.st_ino, before.st_mtime_ns), (after.st_ino, after.st_mtime_ns))

        # 3. A term that left the source stays in the list.
        second_src.write_text(
            json.dumps(["가상둘째", "Qexel Vorn", "999-0000-0123"], ensure_ascii=False),
            encoding="utf-8",
        )
        r_left = self.run_script(second_names=second_src)
        self.assertEqual(r_left.returncode, 0, r_left.stderr)
        terms2_after = roster_terms(second_roster)
        self.assertEqual(terms2_after, terms2)
        self.assertEqual(json.loads(r_left.stdout)["second_terms"], len(terms2_after))

        # 4. Absent with an old roster-studio.json: keeps existing file and still uses it.
        second_src.unlink()
        kept_bytes = second_roster.read_bytes()
        kept_stat = os.stat(second_roster)
        make_clone(self.platforms, "repo-kept", {"hit.txt": b"Qexel Vorn\n"})
        r_kept = self.run_script(second_names=second_src)
        self.assertEqual(r_kept.returncode, 1)
        self.assertEqual(second_roster.read_bytes(), kept_bytes)
        kept_after = os.stat(second_roster)
        self.assertEqual((kept_stat.st_ino, kept_stat.st_mtime_ns), (kept_after.st_ino, kept_after.st_mtime_ns))
        s_kept = json.loads(r_kept.stdout)
        self.assertEqual(s_kept["second_terms"], len(terms2_after))
        by_name = {r["name"]: r for r in s_kept["repos"]}
        self.assertEqual(by_name["repo-kept"]["files"], 1)
        self.assertEqual(by_name["repo-kept"]["lines"], 1)

    def test_second_names_absent_with_existing_roster_is_a_fault(self) -> None:
        self.default_store()
        second_src = self.tmp / "names.json"
        second_roster = self.target.parent / "roster-studio.json"

        # Neither source nor list exists: no fault.
        r_neither = self.run_script(second_names=second_src)
        self.assertEqual((r_neither.returncode, r_neither.stderr), (0, ""))
        self.assertEqual(json.loads(r_neither.stdout)["faults"], [])
        self.assertFalse(second_roster.exists())

        # Build the list, then remove the source with no repo hit: fault, exit 1, list unchanged.
        second_src.write_text(json.dumps(["Qexel Vorn"], ensure_ascii=False), encoding="utf-8")
        self.assertEqual(self.run_script(second_names=second_src).returncode, 0)
        kept = second_roster.read_bytes()
        second_src.unlink()
        r_fault = self.run_script(second_names=second_src)
        self.assertEqual(r_fault.returncode, 1)
        self.assertEqual(r_fault.stderr, "pupil-terms: second_names_absent\n")
        summary = json.loads(r_fault.stdout)
        self.assertEqual(summary["faults"], ["second_names_absent"])
        self.assertEqual(summary["second_terms"], 1)
        self.assertEqual(second_roster.read_bytes(), kept)

    def test_second_names_refusals_keep_existing_roster_studio(self) -> None:
        self.default_store()
        second_src = self.tmp / "names.json"
        second_roster = self.target.parent / "roster-studio.json"
        second_src.write_text(json.dumps(["Qexel Vorn"], ensure_ascii=False), encoding="utf-8")
        self.assertEqual(self.run_script(second_names=second_src).returncode, 0)
        original = second_roster.read_bytes()
        second_src.unlink()

        # Symlink
        real_src = self.tmp / "real-names.json"
        real_src.write_text(json.dumps(["가상둘째"], ensure_ascii=False), encoding="utf-8")
        second_src.symlink_to(real_src)
        r = self.run_script(second_names=second_src)
        self.assertEqual(r.returncode, 1)
        self.assertIn("second_names_unreadable", r.stderr)
        self.assertEqual(second_roster.read_bytes(), original)
        second_src.unlink()

        # Wrong forms, empty, only placeholders/short strings, oversized (> 1 MiB)
        bad_cases: list[tuple[str, bytes]] = [
            ("not_json", b"{bad"),
            ("object", b'{"student_name": "Qexel Vorn"}'),
            ("non_string", b'["Qexel Vorn", 123]'),
            ("empty_list", b"[]"),
            ("only_placeholders", b'["test", "example", "a"]'),
            ("oversized", b'["' + b"A" * (1024 * 1024) + b'"]'),
            ("invalid_utf8", b"\xff\xfe"),
        ]
        for label, payload in bad_cases:
            with self.subTest(case=label):
                second_src.write_bytes(payload)
                r = self.run_script(second_names=second_src)
                self.assertEqual(r.returncode, 1, label)
                self.assertIn("second_names_unreadable", r.stderr, label)
                self.assertEqual(second_roster.read_bytes(), original, label)
                for leak in ("Qexel Vorn", "가상둘째"):
                    self.assertNotIn(leak, r.stdout + r.stderr)

    def test_second_names_scan_hangul_prefix_boundary_and_no_leaks(self) -> None:
        self.default_store()
        second_src = self.tmp / "names.json"
        second_src.write_text(
            json.dumps(["가상둘째", "Qexel Vorn", "999-0000-0123"], ensure_ascii=False),
            encoding="utf-8",
        )
        # Inside a longer Hangul word: must NOT hit.
        make_clone(
            self.platforms,
            "repo-inside-word",
            {"old.txt": "머가상둘째의 기록\n한가상둘째\n".encode("utf-8")},
        )
        # Start of line / start of word / after space / punctuation / both on same line: MUST hit.
        make_clone(
            self.platforms,
            "repo-word-start",
            {
                "a.txt": "가상둘째\n안녕 가상둘째\n머가상둘째와 가상둘째\n머가상둘째만\n".encode("utf-8"),
                "b.txt": b"call 99900000123 today\n",
            },
        )
        # First list term still counts even when preceded by a Hangul syllable.
        make_clone(
            self.platforms,
            "repo-first-hangul",
            {"c.txt": "머Zelda Quillfeather\n".encode("utf-8")},
        )
        # Overlap on same line counts once.
        make_clone(
            self.platforms,
            "repo-overlap",
            {"d.txt": "Zelda Quillfeather and Qexel Vorn\n".encode("utf-8")},
        )

        res = self.run_script(second_names=second_src)
        self.assertEqual(res.returncode, 1)
        self.assertEqual(len(res.stdout.splitlines()), 1)
        summary = json.loads(res.stdout)
        by_name = {r["name"]: r for r in summary["repos"]}
        self.assertEqual(
            by_name["repo-inside-word"],
            {"name": "repo-inside-word", "status": "ok", "files": 0, "lines": 0},
        )
        self.assertEqual(
            by_name["repo-word-start"],
            {"name": "repo-word-start", "status": "ok", "files": 2, "lines": 4},
        )
        self.assertEqual(
            by_name["repo-first-hangul"],
            {"name": "repo-first-hangul", "status": "ok", "files": 1, "lines": 1},
        )
        self.assertEqual(
            by_name["repo-overlap"],
            {"name": "repo-overlap", "status": "ok", "files": 1, "lines": 1},
        )
        combined = res.stdout + res.stderr
        for leak in ("가상둘째", "머가상둘째", "Qexel Vorn", "999-0000-0123", "99900000123", "Zelda Quillfeather"):
            self.assertNotIn(leak, combined)

        # Removing the hit repos leaves only repo-inside-word -> exit 0.
        for name in ("repo-word-start", "repo-first-hangul", "repo-overlap"):
            shutil.rmtree(self.platforms / name)
        res_ok = self.run_script(second_names=second_src)
        self.assertEqual(res_ok.returncode, 0, res_ok.stderr)

    # Invented names that bring a cache to the floor of 100; a test looks at the names beside them.
    FILL = frozenset(f"가상채움{n:03d}" for n in range(100))

    def lms_roster(self) -> set[str]:
        return roster_terms(self.target.parent / "roster-lms.json") - self.FILL

    def make_lms(self, payloads: list[object], *, fill: int = 100) -> Path:
        path = self.tmp / "lms-cache.sqlite"
        payloads = [*payloads, *({"student_name": name} for name in sorted(self.FILL)[:fill])]
        for name in (path.name, f"{path.name}-wal", f"{path.name}-shm"):
            (self.tmp / name).unlink(missing_ok=True)
        con = sqlite3.connect(path)
        con.execute(
            "CREATE TABLE cache_payload_envelope (cache_key TEXT PRIMARY KEY, payload_json TEXT NOT NULL)"
        )
        con.executemany(
            "INSERT INTO cache_payload_envelope VALUES (?, ?)",
            [
                (f"k{n}", p if isinstance(p, str) else json.dumps(p, ensure_ascii=n % 2 == 0))
                for n, p in enumerate(payloads)
            ],
        )
        con.commit()
        con.close()
        return path

    def test_lms_names_are_the_pupils_only_and_never_leave(self) -> None:
        self.default_store()
        roster = self.target.parent / "roster-lms.json"
        r = self.run_script()
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(json.loads(r.stdout)["lms_terms"], 0)
        self.assertFalse(roster.exists())

        lms = self.make_lms(
            [
                {"todayClass": [{"student_name": "  가상셋째 ", "group_name": "가상반이름"}]},
                {"student": {"studentName": "가상넷째", "studentKey": 7}},
                {"students": [{"user_key": 1, "user_name": "가상다섯"}, {"user_name": "test"}]},
                {"staff": [{"user_name": "가상직원"}], "teacher_name": "가상교사", "name": "가상단원"},
                {"student_name": "가나", "studentName": "test"},
                {"student_name": "박경찬", "studentName": "테스트"},
                {"student_name": None, "studentName": 1234567, "students": ["x", None]},
            ]
        )
        con = sqlite3.connect(lms)
        con.execute("CREATE TABLE extra (id INTEGER, student_name TEXT)")
        con.execute("INSERT INTO extra VALUES (1, 'Orla Pennant')")
        con.commit()
        con.close()
        r = self.run_script(lms_cache=lms)
        self.assertEqual(r.returncode, 0, r.stderr)
        four = {"Orla Pennant", "가상넷째", "가상다섯", "가상셋째"}
        self.assertEqual(
            json.loads(roster.read_text(encoding="utf-8")),
            [{"student_name": n} for n in sorted(four | self.FILL)],
        )
        self.assertEqual(stat.S_IMODE(os.lstat(roster).st_mode), 0o600)
        self.assertEqual(json.loads(r.stdout)["lms_terms"], 104)
        self.assertEqual(json.loads(r.stdout)["faults"], [])
        self.assertNotIn("가상셋째", self.target.read_text(encoding="utf-8"))
        for leak in ("Orla", "가상", "roster-lms.json", str(self.tmp)):
            self.assertNotIn(leak, r.stdout + r.stderr)

        # A name gone from the cache stays, a new one comes, and nothing is written twice.
        lms = self.make_lms([{"student_name": "가상여섯"}])
        self.assertEqual(self.run_script(lms_cache=lms).returncode, 0)
        self.assertEqual(self.lms_roster(), four | {"가상여섯"})
        before = os.stat(roster)
        self.assertEqual(self.run_script(lms_cache=lms).returncode, 0)
        self.assertEqual((before.st_ino, before.st_mtime_ns), (os.stat(roster).st_ino, os.stat(roster).st_mtime_ns))

        # Only a name that is no pupil's goes.
        data = json.loads(roster.read_text(encoding="utf-8"))
        roster.write_text(json.dumps([*data, {"student_name": "테스트"}]), encoding="utf-8")
        self.assertEqual(self.run_script(lms_cache=lms).returncode, 0)
        self.assertEqual(self.lms_roster(), four | {"가상여섯"})

        # Absent source: a fault, and the old file stays and is used.
        lms.unlink()
        kept = roster.read_bytes()
        make_clone(self.platforms, "repo-kept", {"hit.txt": "가상셋째\n".encode()})
        r = self.run_script(lms_cache=lms)
        self.assertEqual(r.returncode, 1)
        self.assertEqual(roster.read_bytes(), kept)
        summary = json.loads(r.stdout)
        self.assertEqual((summary["lms_terms"], summary["faults"]), (105, ["lms_names_unreadable"]))
        self.assertEqual(summary["repos"][0]["files"], 1)

    def test_lms_names_are_read_while_another_process_writes(self) -> None:
        self.default_store()
        lms = self.make_lms([{"student_name": "가상셋째"}])
        writer = sqlite3.connect(lms, isolation_level=None)
        self.addCleanup(writer.close)
        writer.execute("PRAGMA journal_mode=WAL")
        add = "INSERT INTO cache_payload_envelope VALUES (?, ?)"
        writer.execute(add, ("late", json.dumps({"studentName": "가상넷째"})))
        writer.execute("BEGIN IMMEDIATE")
        writer.execute(add, ("open", json.dumps({"studentName": "가상다섯"})))
        self.assertGreater(os.stat(f"{lms}-wal").st_size, 0)
        r = self.run_script(lms_cache=lms)
        self.assertEqual(r.returncode, 0, r.stderr)
        # Committed only in the write-ahead log: seen; not committed: not seen.
        self.assertEqual(self.lms_roster(), {"가상셋째", "가상넷째"})
        writer.execute("COMMIT")

    def test_a_bad_lms_source_is_told_and_stops_nothing_else(self) -> None:
        self.default_store()
        make_clone(self.platforms, "repo-kept", {"hit.txt": "가상셋째\n".encode()})
        second = self.tmp / "names.json"
        roster = self.target.parent / "roster-lms.json"
        r = self.run_script(lms_cache=self.make_lms([{"student_name": "가상셋째"}]))
        self.assertEqual((r.returncode, r.stderr), (1, ""))
        kept = roster.read_bytes()
        count = 0

        def refused(label: str, path: Path, code: str = "lms_names_unreadable") -> None:
            nonlocal count
            count += 1
            # Both other lists get a new name in the same run, and the scan still finds a name of the third.
            pupil = f"Pupil Number{count}"
            make_store(self.db, heads=[("student", f"pupil-n{k}", {"name": f"Pupil Number{k}"}) for k in range(count + 1)])
            second.write_text(json.dumps([f"Qexel Vorn{count}"]), encoding="utf-8")
            with self.subTest(case=label):
                r = self.run_script(lms_cache=path, second_names=second)
                self.assertEqual(r.returncode, 1)
                self.assertEqual(r.stderr, f"pupil-terms: {code}\npupil-terms: terms_dropped\n")  # the bed's first pupils are gone too
                summary = json.loads(r.stdout)
                self.assertEqual(summary["faults"], [code, "terms_dropped"])
                self.assertEqual(roster.read_bytes(), kept)
                self.assertIn(pupil, roster_terms(self.target))
                self.assertIn(f"Qexel Vorn{count}", roster_terms(roster.with_name("roster-studio.json")))
                self.assertEqual(summary["repos"], [{"name": "repo-kept", "status": "ok", "files": 1, "lines": 1}])

        good = self.make_lms([{"student_name": "가상넷째"}])
        link = self.tmp / "link.sqlite"
        link.symlink_to(good)
        refused("symlink", link)
        refused("directory", self.old_dir)
        damaged = self.tmp / "damaged.sqlite"
        damaged.write_bytes(b"no database, student_name")
        refused("no database", damaged)
        refused("payload that is no JSON", self.make_lms(['{"student_name": "가상넷째"']))
        refused("no name at all", self.make_lms([{"lesson": 1}], fill=0), "lms_names_few")
        left_out = [{"student_name": n} for n in ("test", "가나", "박경찬")]
        refused("only what is left out", self.make_lms(left_out, fill=0), "lms_names_few")
        refused("99 names", self.make_lms([], fill=99), "lms_names_few")

    def test_a_bad_store_or_second_source_stops_no_other_list(self) -> None:
        self.default_store()
        second, lms = self.tmp / "names.json", self.make_lms([{"student_name": "가상셋째"}])
        second.write_text(json.dumps(["Qexel Vorn"]), encoding="utf-8")
        self.assertEqual(self.run_script(second_names=second, lms_cache=lms).returncode, 0)
        first, two = self.target.read_bytes(), self.target.with_name("roster-studio.json")
        make_clone(self.platforms, "repo-first", {"a.txt": b"Zelda Quillfeather\n"})

        # The academy store is gone: its list stays and is searched, the other two are brought up to date.
        self.db.rename(self.tmp / "away.sqlite")
        second.write_text(json.dumps(["Second Newcomer"]), encoding="utf-8")
        r = self.run_script(second_names=second, lms_cache=self.make_lms([{"student_name": "가상넷째"}]))
        summary = json.loads(r.stdout)
        self.assertEqual((r.returncode, summary["faults"], summary["pupils"]), (1, ["store_unreadable"], None))
        self.assertEqual(self.target.read_bytes(), first)
        self.assertEqual(roster_terms(two), {"Qexel Vorn", "Second Newcomer"})
        self.assertEqual(self.lms_roster(), {"가상셋째", "가상넷째"})
        self.assertEqual(summary["repos"][0]["files"], 1)
        (self.tmp / "away.sqlite").rename(self.db)

        # The second source is broken: the third goes on.
        second.write_text("{bad", encoding="utf-8")
        r = self.run_script(second_names=second, lms_cache=self.make_lms([{"student_name": "가상다섯"}]))
        self.assertEqual((r.returncode, json.loads(r.stdout)["faults"]), (1, ["second_names_unreadable"]))
        self.assertIn("가상다섯", self.lms_roster())

        # A list that cannot be read is told once, though it is tried again for the scan; two such lists are told twice.
        second.write_text(json.dumps(["Qexel Vorn"]), encoding="utf-8")
        for broken in ((two,), (self.target,), (self.target, two)):
            kept = [path.read_bytes() for path in broken]
            for path in broken: path.write_text("{", encoding="utf-8")
            r = self.run_script(second_names=second, lms_cache=lms)
            self.assertEqual((r.returncode, json.loads(r.stdout)["faults"]), (1, ["target_unreadable"] * len(broken)))
            self.assertEqual(r.stderr, "pupil-terms: target_unreadable\n" * len(broken))
            for path, old in zip(broken, kept): path.write_bytes(old)

        # Without any first list the others are still searched, and that is a fault.
        self.target.unlink()
        self.db.unlink()
        make_clone(self.platforms, "repo-third", {"a.txt": "가상다섯\n".encode()})
        r = self.run_script(lms_cache=self.make_lms([]))
        self.assertEqual((r.returncode, json.loads(r.stdout)["terms"]), (1, 0))
        self.assertEqual([x["files"] for x in json.loads(r.stdout)["repos"]], [0, 1])

    def test_first_list_keeps_a_dropped_term_and_takes_a_new_one(self) -> None:
        self.default_store()
        self.assertEqual(self.run_script().returncode, 0)
        old = roster_terms(self.target)
        make_store(self.db, heads=[("student", "new-pupil", {"name": "Nova Pupil", "student_id": "NP7001"})])
        r = self.run_script()
        self.assertEqual((r.returncode, json.loads(r.stdout)["faults"]), (1, ["terms_dropped"]))
        self.assertEqual(roster_terms(self.target), old | {"Nova Pupil", "NP7001", "new-pupil", "new_pupil"})

    def test_lms_names_scan_word_start_and_count_only_clone(self) -> None:
        self.default_store()
        lms = self.make_lms([{"student_name": "가상셋째"}])
        make_clone(self.platforms, "repo-inside-word", {"a.txt": "머가상셋째의 기록\n".encode()})
        text = {"b.txt": "문단 가상셋째 정리\n".encode()}
        make_clone(self.platforms, "academy-platform", text)
        r = self.run_script(lms_cache=lms)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(
            json.loads(r.stdout)["repos"],
            [
                {"name": "academy-platform", "status": "ok", "files": 0, "lines": 0, "lms_files": 1},
                {"name": "repo-inside-word", "status": "ok", "files": 0, "lines": 0},
            ],
        )

        # The same text anywhere else fails the run.
        make_clone(self.platforms, "repo-word-start", text)
        r = self.run_script(lms_cache=lms)
        self.assertEqual(r.returncode, 1)
        self.assertEqual(
            json.loads(r.stdout)["repos"][-1],
            {"name": "repo-word-start", "status": "ok", "files": 1, "lines": 1},
        )
        shutil.rmtree(self.platforms / "repo-word-start")

        # A term of the first two lists still fails the run in the counted clone.
        second = self.tmp / "names.json"
        second.write_text(json.dumps(["가상둘째"]), encoding="utf-8")
        for body in (b"Zelda Quillfeather\n", "가상둘째\n".encode()):
            shutil.rmtree(self.platforms / "academy-platform")
            make_clone(self.platforms, "academy-platform", {"c.txt": body})
            r = self.run_script(lms_cache=lms, second_names=second)
            self.assertEqual(r.returncode, 1)
            self.assertEqual(json.loads(r.stdout)["repos"][0]["files"], 1)

    def test_pg_reads_only_pg_ignores_stale_sqlite_and_handles_faults(self) -> None:
        # Stale SQLite file holds a different pupil than PostgreSQL.
        make_store(
            self.db,
            heads=[
                (
                    "student",
                    "stale-sqlite-01",
                    {
                        "name": "Stale Sqlite Pupil",
                        "slug": "stale-sqlite-01",
                        "student_id": "SQ1111",
                    },
                )
            ],
        )
        pg_rows = [
            (
                "pg-only-01",
                json.dumps(
                    {
                        "name": {"kind": "text", "value": "Postgres Only Pupil"},
                        "slug": {"kind": "text", "value": "pg-only-01"},
                        "student_id": {"kind": "text", "value": "PG9901"},
                    }
                ),
            ),
            (
                "pg-only-01",
                json.dumps(
                    {
                        "name": "Postgres Only Pupil",
                        "slug": "pg-only-01",
                        "student_id": "PG9901",
                    }
                ),
            ),
            (
                "pg-retracted-02",
                json.dumps(
                    {
                        "name": "Retracted Pg Pupil",
                        "slug": "pg-retracted-02",
                        "student_id": "PG9902",
                    }
                ),
            ),
        ]
        sock_dir = Path(tempfile.mkdtemp(prefix="pgs."))
        self.addCleanup(shutil.rmtree, sock_dir, True)
        marker = self.db.parent / "backend.json"
        marker.write_bytes(make_pg_marker(sock_dir, 5432))

        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows) as srv:
            res = self.run_script()
            self.assertEqual(res.returncode, 0, res.stderr)
            self.assertEqual(len(srv.queries), 1)
            self.assertIn('"academy_memory"."history"', srv.queries[0])
            self.assertIn('"academy_memory"."heads"', srv.queries[0])
            self.assertNotIn("retracted", srv.queries[0].lower())

        summary = json.loads(res.stdout)
        self.assertEqual(summary["pupils"], 2)
        terms = roster_terms(self.target)
        self.assertIn("Postgres Only Pupil", terms)
        self.assertIn("Retracted Pg Pupil", terms)
        self.assertIn("PG9901", terms)
        self.assertNotIn("Stale Sqlite Pupil", terms)
        self.assertNotIn("stale-sqlite-01", terms)
        self.assertNotIn("SQ1111", terms)
        for leak in ("Postgres Only Pupil", "Retracted Pg Pupil", "PG9901", "PG9902"):
            self.assertNotIn(leak, res.stdout + res.stderr)

        # Also works when the stale SQLite file is absent.
        self.db.unlink()
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows):
            res_no_sqlite = self.run_script()
            self.assertEqual(res_no_sqlite.returncode, 0, res_no_sqlite.stderr)
            self.assertFalse(json.loads(res_no_sqlite.stdout)["written"])

        original = self.target.read_bytes()

        # No server listening.
        r = self.run_script()
        self.assertEqual(r.returncode, 1)
        self.assertIn("store_unreadable", r.stderr)
        self.assertEqual(self.target.read_bytes(), original)

        # Server returns ErrorResponse.
        with FakePgUnixServer(sock_dir, 5432, error_code="42P01"):
            r = self.run_script()
            self.assertEqual(r.returncode, 1)
            self.assertIn("store_unreadable", r.stderr)
            self.assertNotIn("secret-row-must-not-leak", r.stdout + r.stderr)
            self.assertEqual(self.target.read_bytes(), original)

        # Connection cut in the middle of rows.
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows, cut_after_rows=1):
            r = self.run_script()
            self.assertEqual(r.returncode, 1)
            self.assertIn("store_unreadable", r.stderr)
            self.assertEqual(self.target.read_bytes(), original)

        # Marker without the domain.
        marker.write_bytes(
            make_pg_marker(
                sock_dir, 5432, domains=[{"name": "other_domain", "pg_schema": "other_domain"}]
            )
        )
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows):
            r = self.run_script()
            self.assertEqual(r.returncode, 1)
            self.assertIn("store_unreadable", r.stderr)
            self.assertEqual(self.target.read_bytes(), original)

        # Invalid row form (non-JSON fields).
        marker.write_bytes(make_pg_marker(sock_dir, 5432))
        with FakePgUnixServer(sock_dir, 5432, rows=[("bad-key", "{not-json")]):
            r = self.run_script()
            self.assertEqual(r.returncode, 1)
            self.assertIn("store_unreadable", r.stderr)
            self.assertNotIn("bad-key", r.stdout + r.stderr)
            self.assertEqual(self.target.read_bytes(), original)

        # Marker changes while PG rows are read -> store_moved.
        def flip_marker(_sql: str) -> None:
            marker.write_text('{"backend":"sqlite"}', encoding="utf-8")

        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows, on_query=flip_marker):
            r = self.run_script()
            self.assertEqual(r.returncode, 1)
            self.assertIn("store_moved", r.stderr)
            self.assertEqual(self.target.read_bytes(), original)

    def test_check_store_flag_modes_and_help(self) -> None:
        help_res = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--help"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(help_res.returncode, 0)
        self.assertIn("--check-store", help_res.stdout)

        # SQLite with duplicate key across heads and history -> counts distinct keys.
        make_store(
            self.db,
            heads=[
                ("student", "alpha-01", {"name": "Alpha Secret", "student_id": "AL1001"}),
                ("student", "beta-02", {"name": "Beta Secret", "student_id": "BE1002"}),
            ],
            history=[
                ("student", "alpha-01", {"name": "Alpha Old", "student_id": "AL1001"}),
            ],
        )
        absent_target = self.tmp / "no-write-dir" / "roster.json"
        r_lite = subprocess.run(
            [
                "python3",
                "-I",
                "-B",
                str(SCRIPT),
                "--check-store",
                "--academy-db",
                str(self.db),
                "--target",
                str(absent_target),
            ],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_lite.returncode, 0, r_lite.stderr)
        self.assertEqual(len(r_lite.stdout.splitlines()), 1)
        self.assertEqual(
            json.loads(r_lite.stdout), {"ok": True, "store": "sqlite", "pupils": 2}
        )
        self.assertFalse(absent_target.parent.exists())
        for leak in ("Alpha Secret", "Beta Secret", "alpha-01", "beta-02", "AL1001"):
            self.assertNotIn(leak, r_lite.stdout + r_lite.stderr)

        # PostgreSQL
        sock_dir = Path(tempfile.mkdtemp(prefix="pgc."))
        self.addCleanup(shutil.rmtree, sock_dir, True)
        marker = self.db.parent / "backend.json"
        marker.write_bytes(make_pg_marker(sock_dir, 5432))
        pg_rows = [
            ("pg-1", json.dumps({"name": "Gamma Secret", "student_id": "GM1003"})),
            ("pg-1", json.dumps({"name": "Gamma Old", "student_id": "GM1003"})),
            ("pg-2", json.dumps({"name": "Delta Secret", "student_id": "DL1004"})),
        ]
        with FakePgUnixServer(sock_dir, 5432, rows=pg_rows):
            r_pg = subprocess.run(
                [
                    "python3",
                    "-I",
                    "-B",
                    str(SCRIPT),
                    "--check-store",
                    "--academy-db",
                    str(self.db),
                    "--target",
                    str(absent_target),
                ],
                capture_output=True,
                text=True,
            )
        self.assertEqual(r_pg.returncode, 0, r_pg.stderr)
        self.assertEqual(len(r_pg.stdout.splitlines()), 1)
        self.assertEqual(
            json.loads(r_pg.stdout), {"ok": True, "store": "postgresql", "pupils": 2}
        )
        self.assertFalse(absent_target.parent.exists())
        for leak in ("Gamma Secret", "Delta Secret", "pg-1", "pg-2", "GM1003"):
            self.assertNotIn(leak, r_pg.stdout + r_pg.stderr)

        # Faults: store_unreadable, store_empty, store_moved.
        r_unavail = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(self.db)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_unavail.returncode, 1)
        self.assertEqual(len(r_unavail.stdout.splitlines()), 1)
        self.assertEqual(
            json.loads(r_unavail.stdout),
            {"ok": False, "error": {"code": "store_unreadable"}},
        )

        with FakePgUnixServer(sock_dir, 5432, rows=[]):
            r_empty = subprocess.run(
                ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(self.db)],
                capture_output=True,
                text=True,
            )
        self.assertEqual(r_empty.returncode, 1)
        self.assertEqual(len(r_empty.stdout.splitlines()), 1)
        self.assertEqual(
            json.loads(r_empty.stdout),
            {"ok": False, "error": {"code": "store_empty"}},
        )

        marker.write_text("{invalid", encoding="utf-8")
        r_moved = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(self.db)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_moved.returncode, 1)
        self.assertEqual(len(r_moved.stdout.splitlines()), 1)
        self.assertEqual(
            json.loads(r_moved.stdout),
            {"ok": False, "error": {"code": "store_moved"}},
        )
        self.assertFalse(absent_target.parent.exists())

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
            (
                "student",
                "wal-alpha-01",
                json.dumps({"name": "Wal Alpha", "student_id": "WA1001"}),
            ),
        )
        con.commit()
        con.close()
        self.assertEqual(sorted(p.name for p in wal_dir.iterdir()), ["academy_memory.sqlite"])
        before_bytes = wal_db.read_bytes()

        # (a) --check-store leaves directory entries and file bytes unchanged.
        r_check = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(wal_db)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_check.returncode, 0, r_check.stderr)
        self.assertEqual(json.loads(r_check.stdout), {"ok": True, "store": "sqlite", "pupils": 1})
        self.assertEqual(sorted(p.name for p in wal_dir.iterdir()), ["academy_memory.sqlite"])
        self.assertEqual(wal_db.read_bytes(), before_bytes)

        # (a) normal run also leaves directory entries and file bytes unchanged.
        r_run = self.run_script(db=wal_db)
        self.assertEqual(r_run.returncode, 0, r_run.stderr)
        self.assertEqual(json.loads(r_run.stdout)["pupils"], 1)
        self.assertEqual(sorted(p.name for p in wal_dir.iterdir()), ["academy_memory.sqlite"])
        self.assertEqual(wal_db.read_bytes(), before_bytes)

        # (b) pupil only in -wal (held open, uncheckpointed) is read.
        writer = sqlite3.connect(wal_db, isolation_level=None)
        self.addCleanup(writer.close)
        writer.execute("PRAGMA wal_autocheckpoint=0")
        writer.execute("BEGIN IMMEDIATE")
        writer.execute(
            "INSERT INTO heads VALUES (?, ?, ?)",
            (
                "student",
                "wal-beta-02",
                json.dumps({"name": "Wal Beta", "student_id": "WB2002"}),
            ),
        )
        writer.execute("COMMIT")
        wal_sidecar = wal_dir / "academy_memory.sqlite-wal"
        self.assertTrue(wal_sidecar.is_file() and wal_sidecar.stat().st_size > 0)
        with sqlite3.connect(f"{wal_db.resolve().as_uri()}?mode=ro&immutable=1", uri=True) as imm:
            self.assertEqual(imm.execute("SELECT count(*) FROM heads").fetchone()[0], 1)

        r_wal_check = subprocess.run(
            ["python3", "-I", "-B", str(SCRIPT), "--check-store", "--academy-db", str(wal_db)],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_wal_check.returncode, 0, r_wal_check.stderr)
        self.assertEqual(json.loads(r_wal_check.stdout), {"ok": True, "store": "sqlite", "pupils": 2})

        r_wal_run = self.run_script(db=wal_db)
        self.assertEqual(r_wal_run.returncode, 0, r_wal_run.stderr)
        self.assertEqual(json.loads(r_wal_run.stdout)["pupils"], 2)
        self.assertIn("Wal Beta", roster_terms(self.target))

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
            ("student", "retry-one", json.dumps({"name": "Retry One", "student_id": "RO1001"})),
        )
        con.commit()
        con.close()

        driver = f"""
import importlib.machinery, importlib.util, json, os, sqlite3, sys
store_mod_path = {str(REPO / "scripts" / "ap_pupil_store.py")!r}
loader = importlib.machinery.SourceFileLoader("ap_pupil_store", store_mod_path)
spec = importlib.util.spec_from_loader(loader.name, loader)
mod = importlib.util.module_from_spec(spec)
loader.exec_module(mod)
db = {str(wal_db)!r}
mode = sys.argv[1]
real_connect = sqlite3.connect
state = {{"calls": 0}}

def mutate(seq):
    c = real_connect(db)
    c.execute(
        "INSERT INTO heads VALUES (?, ?, ?)",
        ("student", f"retry-new-{{seq}}", json.dumps({{"name": f"Retry New {{seq}}", "student_id": f"RN100{{seq}}"}})),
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
try:
    store, rows = mod.pupil_rows(db)
    print(json.dumps({{"ok": True, "store": store, "calls": state["calls"], "keys": sorted({{k for k, _ in rows}})}}))
except mod.PupilStoreError as exc:
    print(json.dumps({{"ok": False, "code": exc.code, "calls": state["calls"]}}))
"""
        r_once = subprocess.run(
            ["python3", "-I", "-B", "-c", driver, "once"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_once.returncode, 0, r_once.stderr)
        self.assertEqual(
            json.loads(r_once.stdout),
            {"ok": True, "store": "sqlite", "calls": 2, "keys": ["retry-new-1", "retry-one"]},
        )

        r_always = subprocess.run(
            ["python3", "-I", "-B", "-c", driver, "always"],
            capture_output=True,
            text=True,
        )
        self.assertEqual(r_always.returncode, 0, r_always.stderr)
        self.assertEqual(
            json.loads(r_always.stdout),
            {"ok": False, "code": "store_unreadable", "calls": 3},
        )


if __name__ == "__main__":
    unittest.main()
