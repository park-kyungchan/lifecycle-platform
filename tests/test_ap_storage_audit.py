"""Wave 12 tests for scripts/ap-storage-audit (F8 Git filters, F9 Docker socket/redaction, read-only, work@58)."""
import hashlib
import http.server
import json
import os
import shutil
import socketserver
import subprocess
import sys
import tempfile
import threading
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
AUDIT = REPO / "scripts" / "ap-storage-audit"


class _UnixDockerServer(socketserver.ThreadingMixIn, socketserver.UnixStreamServer):
    allow_reuse_address = True


class _DockerHandler(http.server.BaseHTTPRequestHandler):
    def log_message(self, format, *args):
        return

    def do_GET(self):
        if self.path == "/volumes":
            payload = {
                "Volumes": [{
                    "Name": "vol_safe_1",
                    "Driver": "local",
                    "Mountpoint": "/var/lib/docker/volumes/SECRET_PATH/_data",
                    "Labels": {"token": "SUPER_SECRET_LABEL"},
                    "Options": {"password": "SUPER_SECRET_OPTION"},
                }]
            }
        elif self.path.startswith("/containers/json"):
            payload = [{"Mounts": [{"Type": "volume", "Name": "vol_safe_1"}]}]
        else:
            self.send_response(404)
            self.end_headers()
            return
        body = json.dumps(payload).encode("utf-8")
        self.send_response(200)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)


class ApStorageAuditTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="w12-audit-test."))
        self.addCleanup(shutil.rmtree, self.tmp, True)

    # spec: specs/ap/archive.md#R42
    # F8: sentinel filter.*.clean / filter.*.process repo must NOT execute filter command
    def test_f8_git_filter_helper_is_never_executed(self):
        work = self.tmp / "work"
        wt = work / "t1" / "wt" / "repo"
        wt.mkdir(parents=True)
        sentinel = self.tmp / "FILTER_RAN"
        subprocess.run(["git", "-C", str(wt), "init", "-b", "main"], check=True, capture_output=True)
        subprocess.run(["git", "-C", str(wt), "config", "user.name", "t"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "user.email", "t@e"], check=True)
        (wt / ".gitattributes").write_text("*.txt filter=evil\n")
        (wt / "a.txt").write_text("hello\n")
        subprocess.run(["git", "-C", str(wt), "add", "-A"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "filter.evil.clean", f"touch {sentinel}; cat"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "filter.evil.process", f"touch {sentinel}"], check=True)
        subprocess.run(["git", "-C", str(wt), "config", "filter.evil.required", "true"], check=True)
        # Modify working copy to force git status to touch the filter if not disabled
        (wt / "a.txt").write_text("hello world\n")
        if sentinel.exists():
            sentinel.unlink()
        idx_before = hashlib.sha256((wt / ".git" / "index").read_bytes()).hexdigest()
        cp = subprocess.run(
            [
                sys.executable, "-I", "-B", str(AUDIT), "--json",
                "--work-root", str(work),
                "--tmp-root", str(self.tmp / "empty-tmp"),
                "--archive-state", str(self.tmp / "empty-arch"),
                "--ont-v2-root", str(self.tmp / "empty-v2"),
                "--pg-dumps-root", str(self.tmp / "empty-pg"),
                "--skip-docker", "--skip-store",
            ],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(cp.returncode, 0, cp.stderr)
        self.assertFalse(sentinel.exists(), "git filter helper executed during read-only audit!")
        self.assertEqual(hashlib.sha256((wt / ".git" / "index").read_bytes()).hexdigest(), idx_before)
        report = json.loads(cp.stdout)
        self.assertEqual(report["mode"], "read_only_audit")
        self.assertEqual(report["autonomous_reclamation_bytes"], 0)
        self.assertEqual(report["worktrees"][0]["classification"], "protected_store_unreadable")
        # Also invoke hardened _run_git(wt, status) directly to prove filter.* never fires even when store passes
        import importlib.machinery, importlib.util
        loader = importlib.machinery.SourceFileLoader("ap_audit_w12", str(AUDIT))
        spec = importlib.util.spec_from_loader("ap_audit_w12", loader)
        mod = importlib.util.module_from_spec(spec)
        loader.exec_module(mod)
        rc, out, cfg_ok = mod._run_git(str(wt), ["status", "--porcelain=v2", "--ignored=matching", "--untracked-files=all"])
        self.assertTrue(cfg_ok)
        self.assertEqual(rc, 0, out)
        self.assertFalse(sentinel.exists(), "git filter helper executed during direct _run_git status!")
        # Also verify locked/prunable stanza parsing (S5)
        reg, locked = mod._parse_worktree_porcelain(
            f"worktree {wt}\nHEAD abc\nlocked reason here\n\n", str(wt)
        )
        self.assertEqual((reg, locked), (True, True))

    # F9: direct Unix socket query redacts labels, options, mountpoint; rejects nonlocal DOCKER_HOST
    def test_f9_docker_redaction_and_nonlocal_refusal(self):
        sock_path = self.tmp / "docker.sock"
        srv = _UnixDockerServer(str(sock_path), _DockerHandler)
        t = threading.Thread(target=srv.serve_forever, daemon=True)
        t.start()
        try:
            cp = subprocess.run(
                [
                    sys.executable, "-I", "-B", str(AUDIT), "--json",
                    "--work-root", str(self.tmp / "no-w"),
                    "--tmp-root", str(self.tmp / "no-t"),
                    "--archive-state", str(self.tmp / "no-a"),
                    "--ont-v2-root", str(self.tmp / "no-v"),
                    "--pg-dumps-root", str(self.tmp / "no-p"),
                    "--docker-socket", str(sock_path),
                    "--skip-store",
                ],
                capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(cp.returncode, 0, cp.stderr)
            self.assertNotIn("SUPER_SECRET_LABEL", cp.stdout)
            self.assertNotIn("SUPER_SECRET_OPTION", cp.stdout)
            self.assertNotIn("SECRET_PATH", cp.stdout)
            data = json.loads(cp.stdout)
            if os.geteuid() == 0:
                self.assertEqual(data["docker"]["status"], "ok")
                v = data["docker"]["volumes"][0]
                self.assertEqual(v["name"], "vol_safe_1")
                self.assertEqual(v["label_count"], 1)
                self.assertTrue(v["has_driver_options"])
                self.assertEqual(v["referenced_by_count"], 1)
            else:
                self.assertEqual(data["docker"]["error"], "docker_socket_untrusted_owner")

            # Non-local DOCKER_HOST refused even if DOCKER_CONTEXT is set
            env = dict(os.environ, DOCKER_HOST="tcp://evil.example:2376", DOCKER_CONTEXT="remote")
            cp2 = subprocess.run(
                [
                    sys.executable, "-I", "-B", str(AUDIT), "--json",
                    "--work-root", str(self.tmp / "no-w"),
                    "--tmp-root", str(self.tmp / "no-t"),
                    "--archive-state", str(self.tmp / "no-a"),
                    "--ont-v2-root", str(self.tmp / "no-v"),
                    "--pg-dumps-root", str(self.tmp / "no-p"),
                    "--docker-socket", str(sock_path),
                    "--skip-store",
                ],
                env=env, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(json.loads(cp2.stdout)["docker"]["error"], "docker_nonlocal_endpoint")
        finally:
            srv.shutdown()
            srv.server_close()

    # Read-only deferred work@58 candidates + shlex.quote full-arg archive commands + academy_* exclusion
    def test_work58_deferred_candidates_and_archive_commands(self):
        arch = self.tmp / "arch"
        arch.mkdir()
        rid = "session-records-older-14d-20261219T000000Z-deadbeef"
        (arch / "log.jsonl").write_text(json.dumps({
            "id": rid, "class": "session-records", "state": "verified", "bytes": 42, "stable_stream": True,
        }) + "\n")
        v2 = self.tmp / "v2"
        (v2 / "backup").mkdir(parents=True)
        (v2 / "work.sqlite").write_bytes(b"W" * 100)
        (v2 / "academy_secret.sqlite").write_bytes(b"A" * 5000)
        (v2 / "backup" / "work-1.sqlite").write_bytes(b"B" * 50)
        (v2 / "backup" / "academy_1.sqlite").write_bytes(b"C" * 5000)
        (v2 / "backend.json").write_text('{"backend":"postgresql","backend":"sqlite"}')  # dup key rejected!

        cp = subprocess.run(
            [
                sys.executable, "-I", "-B", str(AUDIT), "--json",
                "--work-root", str(self.tmp / "no-w"),
                "--tmp-root", str(self.tmp / "no-t"),
                "--archive-state", str(arch),
                "--ont-v2-root", str(v2),
                "--pg-dumps-root", str(self.tmp / "no-p"),
                "--skip-docker", "--skip-store",
            ],
            capture_output=True, text=True, timeout=30,
        )
        d = json.loads(cp.stdout)
        pc = d["archives"]["prunable_candidates"][0]
        self.assertIn("--key-file", pc["check_restore_cmd"])
        self.assertIn("--owner-word", pc["prune_cmd"])
        self.assertIn("--client", pc["prune_cmd"])
        self.assertIn("--agent", pc["prune_cmd"])
        self.assertIn("--session", pc["prune_cmd"])
        ont_c = [c for c in d["deferred_cold_candidates"] if c["name"] == "ont-v2-frozen"][0]
        self.assertEqual(ont_c["deferred_schema_wave"], "work@58")
        self.assertFalse(ont_c["marker_valid"])
        self.assertEqual(ont_c["marker_error"], "marker_malformed_json")
        # Strictly excludes academy_* files!
        self.assertEqual(ont_c["logical_bytes"], 150)
        # Verify unreadable/symlink log.jsonl surfaces archives.error (S4)
        bad_arch = self.tmp / "bad-arch"
        bad_arch.mkdir()
        (bad_arch / "log.jsonl").symlink_to(self.tmp / "no-such")
        cp_bad = subprocess.run(
            [
                sys.executable, "-I", "-B", str(AUDIT), "--json",
                "--work-root", str(self.tmp / "no-w"),
                "--tmp-root", str(self.tmp / "no-t"),
                "--archive-state", str(bad_arch),
                "--ont-v2-root", str(self.tmp / "no-v"),
                "--pg-dumps-root", str(self.tmp / "no-p"),
                "--skip-docker", "--skip-store",
            ],
            capture_output=True, text=True, timeout=30,
        )
        self.assertEqual(json.loads(cp_bad.stdout)["archives"]["error"], "log_symlink")


if __name__ == "__main__":
    unittest.main()
