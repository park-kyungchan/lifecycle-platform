"""Tests of scripts/ap-pupil-terms, deploy/ap-pupil-terms.{service,timer}, and triage interval."""
from __future__ import annotations

import fcntl
import json
import os
import re
import shutil
import sqlite3
import stat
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

    def test_refuses_a_store_that_moved_and_keeps_the_list(self) -> None:
        self.default_store()
        self.assertEqual(self.run_script().returncode, 0)
        before = self.target.read_bytes()
        marker = self.tmp / "backend.json"
        for body in ('{"backend":"postgresql"}', "{broken", '{"backend":"sqlite","x":1}'):
            marker.write_text(body, encoding="utf-8")
            res = self.run_script()
            self.assertEqual((res.returncode, res.stderr), (1, "pupil-terms: store_moved\n"))
            self.assertEqual(self.target.read_bytes(), before)
        marker.write_text('{"backend":"sqlite"}', encoding="utf-8")
        self.assertEqual(self.run_script().returncode, 0)

    def test_a_scan_that_cannot_look_is_a_failure(self) -> None:
        self.default_store()
        res = self.run_script(platforms=str(self.tmp / "absent"))
        self.assertEqual((res.returncode, res.stderr), (1, "pupil-terms: scan_failed\n"))
        res = self.run_script(extra=str(self.tmp / "absent"))
        self.assertEqual(res.returncode, 1)
        self.assertEqual(json.loads(res.stdout)["repos"][-1]["status"], "error")
        broken = self.platforms / "broken"
        broken.mkdir()
        (broken / ".git").write_text("gitdir: /nowhere\n", encoding="utf-8")
        res = self.run_script()
        self.assertEqual(res.returncode, 1)
        self.assertEqual(json.loads(res.stdout)["repos"][0]["status"], "error")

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

    def test_retired_clone_is_counted_and_is_no_failure(self) -> None:
        self.default_store()
        make_clone(self.platforms, "education-dc-gang-a", {"old.md": b"Zelda Quillfeather\n"})
        res = self.run_script(extra="")
        self.assertEqual(res.returncode, 0, res.stderr)
        self.assertEqual(
            json.loads(res.stdout)["repos"],
            [{"name": "education-dc-gang-a", "status": "retired", "files": 1, "lines": 1}],
        )
        make_clone(self.platforms, "repo-hit", {"a.md": b"Zelda Quillfeather\n"})
        self.assertEqual(self.run_script(extra="").returncode, 1)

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


if __name__ == "__main__":
    unittest.main()
