#!/usr/bin/env python3
"""The upload stream and prove verb of scripts/ap-archive with a real gpg, and the error codes the hook keeps."""
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"
AP_ARCHIVE = SCRIPTS / "ap-archive"


def load(name):
    loader = importlib.machinery.SourceFileLoader(name.replace("-", "_"), str(SCRIPTS / name))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


@unittest.skipUnless(all(shutil.which(t) for t in ("gpg", "gpgconf", "zstd")), "needs gpg, gpgconf and zstd")
class UploadStreamTests(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-pgp."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        self.sent = self.tmp / "sent"
        self.fake("rclone", f"cat > '{self.sent}'")
        self.mod = load("ap-archive")

    def fake(self, name, body):
        path = self.bin / name
        path.write_text(f"#!/bin/sh\n{body}\n")
        path.chmod(0o755)

    def stream(self, recipient):
        with mock.patch.dict(os.environ, {"PATH": f"{self.bin}:{os.environ['PATH']}"}):
            ok, _, count, code = self.mod.stream(b'{"path":"x"}\n', [], 0, str(recipient), "r:d/o")
        return ok, count, code

    def aead_recipient(self):
        """A throwaway key whose preferences ask for AEAD, and its public half as a recipient file."""
        home = self.tmp / "keyhome"
        home.mkdir(mode=0o700)
        gpg = ["gpg", "--homedir", str(home), "--batch", "--quiet", "--pinentry-mode", "loopback", "--passphrase", ""]
        self.addCleanup(subprocess.run, ["gpgconf", "--homedir", str(home), "--kill", "all"], capture_output=True)
        subprocess.run(gpg + ["--default-preference-list", "AES256 OCB SHA512 ZLIB", "--quick-generate-key",
                              "test <test@example.invalid>", "rsa2048", "encr", "never"],
                       check=True, capture_output=True)
        recipient = self.tmp / "recipient.asc"
        recipient.write_bytes(subprocess.run(gpg + ["--armor", "--export"], check=True, capture_output=True).stdout)
        return recipient, gpg

    # spec: specs/ap/archive.md#R14
    # spec: specs/ap/archive.md#R44
    def test_a_key_that_asks_for_aead_is_accepted(self):
        recipient, gpg = self.aead_recipient()
        # A GnuPG of some distributions writes no AEAD whatever the key asks for, so the run forces the packet.
        self.fake("gpg", f'exec "{shutil.which("gpg")}" --force-ocb "$@"')
        ok, count, code = self.stream(recipient)
        self.assertEqual((ok, code), (True, None))
        self.assertEqual(count, self.sent.stat().st_size)
        packets = subprocess.run(gpg + ["--list-packets", str(self.sent)], capture_output=True, text=True).stdout
        self.assertIn("aead encrypted packet", packets)

    # spec: specs/ap/archive.md#R44
    def test_output_that_is_not_openpgp_is_refused_and_nothing_is_sent(self):
        self.fake("gpg", "cat")  # a gpg that passes its input through and ends 0
        ok, _, code = self.stream(self.tmp / "unused")
        self.assertEqual((ok, code), (False, "stream_failed"))
        self.assertFalse(self.sent.exists())
        for plain in (b"plain text", b"SQLite format 3\x00", b"\x28\xb5\x2f\xfd", b""):
            self.assertFalse(self.mod.is_openpgp_packet(plain), plain)

    # spec: specs/ap/archive.md#R44
    def test_a_recipient_file_gpg_refuses_fails_the_stream(self):
        bad = self.tmp / "recipient.asc"
        bad.write_text("not a key")
        ok, _, code = self.stream(bad)
        self.assertEqual((ok, code), (False, "stream_failed"))


class HookErrorCodeTests(unittest.TestCase):
    # spec: specs/ap/archive.md#R3
    def test_the_hook_keeps_every_code_ap_archive_names(self):
        hook = load("ap-disk-archive-hook")
        text = (SCRIPTS / "ap-archive").read_text(encoding="utf-8")
        codes = set(re.findall(r'(?:\b(?:refuse|fail)\(|\bStop\(\d, |\bcode = )"([a-z0-9_]+)"', text))
        self.assertIn("record_not_uploaded", codes)
        self.assertEqual(sorted(codes - hook.ALLOWED_ERROR_CODES), [])
        err = b'{"error":{"code":"record_not_uploaded"}}\n'
        self.assertEqual(hook.extract_error_code(err), "record_not_uploaded")


@unittest.skipUnless(
    all(shutil.which(t) for t in ("gpg", "gpgconf")) and Path("/dev/shm").is_dir(),
    "needs gpg, gpgconf and /dev/shm",
)
class ProveTests(unittest.TestCase):
    """End-to-end tests of `ap-archive prove <id>` with a real throwaway OpenPGP key made inside the test."""

    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-prove."))
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.shm = Path(tempfile.mkdtemp(prefix="ap-prove-shm.", dir="/dev/shm"))
        self.addCleanup(shutil.rmtree, self.shm, True)
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        self.remote = self.tmp / "remote"
        self.state = self.tmp / "state"
        self.state.mkdir(mode=0o700)
        (self.state / "held-paths.json").write_text('{"schema_version":1,"held":[]}\n', encoding="utf-8")
        os.chmod(self.state / "held-paths.json", 0o600)
        self.calls = self.tmp / "calls.log"
        self.recipient, self.secret_key = self._generate_keypair("prove-a")
        self.cfg = self.tmp / "backup.json"
        self.cfg.write_text(
            json.dumps({"remote": "r:vps-store-backup-enc", "recipient": str(self.recipient)}),
            encoding="utf-8",
        )
        self.roots = self.tmp / "roots"
        self.neutral = self.tmp / "neutral-cwd"
        self.neutral.mkdir()
        self.proc = self.tmp / "proc"
        self.proc.mkdir()
        sess = self.roots / "projects" / "p1" / "s1.jsonl"
        sess.parent.mkdir(parents=True)
        sess.write_text(json.dumps({"turn": 1, "msg": "hello", "cwd": str(self.neutral)}) + "\n", encoding="utf-8")
        old = 1793491200  # 2026-11-01T00:00:00Z
        os.utime(sess, (old, old))
        self._install_fake_rclone()
        self._install_fake_gcloud()
        if not shutil.which("zstd"):
            self._install_fake_zstd()

    def _install_fake_zstd(self):
        self._write_fake(
            "zstd",
            """
case "$*" in
  "--version") echo "zstd fake" ;;
  "-q -c") printf 'FAKEZSTD\\n'; exec cat ;;
  "-d -q -c") IFS= read -r h; [ "$h" = FAKEZSTD ] || { cat > /dev/null; exit 1; }; exec cat ;;
  *) exit 9 ;;
esac
""",
        )

    def _generate_keypair(self, label):
        home = self.tmp / f"keyhome-{label}"
        home.mkdir(mode=0o700)
        gpg = ["gpg", "--homedir", str(home), "--batch", "--quiet", "--pinentry-mode", "loopback", "--passphrase", ""]
        self.addCleanup(subprocess.run, ["gpgconf", "--homedir", str(home), "--kill", "all"], capture_output=True)
        subprocess.run(
            gpg + ["--quick-generate-key", f"{label} <{label}@example.invalid>", "rsa2048", "encr", "never"],
            check=True,
            capture_output=True,
        )
        pub = self.tmp / f"{label}.pub.asc"
        sec = self.tmp / f"{label}.sec.asc"
        pub.write_bytes(subprocess.run(gpg + ["--armor", "--export"], check=True, capture_output=True).stdout)
        sec.write_bytes(subprocess.run(gpg + ["--armor", "--export-secret-keys"], check=True, capture_output=True).stdout)
        return pub, sec

    def _write_fake(self, name, body):
        path = self.bin / name
        path.write_text(f"#!/usr/bin/env bash\nset -euo pipefail\n{body}\n", encoding="utf-8")
        path.chmod(0o755)

    def _install_fake_rclone(self):
        self._write_fake(
            "rclone",
            f"""
verb=$1
echo "rclone $*" >> "{self.calls}"
dir() {{ printf '%s/%s' "{self.remote}" "${{1/:/\\/}}"; }}
case "$verb" in
  lsjson)
    d=$(dir "${{!#}}")
    [ -d "$d" ] || exit 3
    python3 -I -c '
import hashlib, json, os, sys
d = sys.argv[1]; out = []
for n in sorted(os.listdir(d)):
    data = open(os.path.join(d, n), "rb").read()
    out.append({{"Path": n, "Name": n, "Size": len(data), "IsDir": False,
                 "Hashes": {{"md5": hashlib.md5(data).hexdigest()}}, "ID": "id-" + n}})
print(json.dumps(out))
' "$d" ;;
  rcat)
    f=$(dir "$2"); mkdir -p "${{f%/*}}"
    cat > "$f" ;;
  cat)
    if [ -n "${{RCLONE_WAIT_MARKER:-}}" ]; then
      printf '%s\n' "$$" > "$RCLONE_WAIT_MARKER"
      exec sleep 60
    fi
    cat -- "$(dir "$2")" ;;
  *) exit 9 ;;
esac
""",
        )

    def _install_fake_gcloud(self):
        self._write_fake(
            "gcloud",
            f"""
echo "gcloud $*" >> "{self.calls}"
echo "CANARY_GCLOUD_STDERR_SECRET" >&2
if [ -n "${{GCLOUD_WAIT_MARKER:-}}" ]; then
  printf '%s\n' "$$" > "$GCLOUD_WAIT_MARKER"
  if [ -n "${{GCLOUD_GO_FILE:-}}" ]; then
    while [ ! -e "$GCLOUD_GO_FILE" ]; do sleep 0.05; done
  else
    exec sleep 60
  fi
fi
if [ -n "${{GCLOUD_FAIL:-}}" ]; then
  exit 1
fi
cat -- "${{GCLOUD_KEY_PATH:-{self.secret_key}}}"
""",
        )

    def _env(self, extra=None):
        env = dict(os.environ)
        env.update(
            {
                "PATH": f"{self.bin}:{os.environ['PATH']}",
                "AP_BACKUP_CONFIG": str(self.cfg),
                "AP_ARCHIVE_STATE": str(self.state),
                "AP_ARCHIVE_ROOTS": str(self.roots),
                "AP_ARCHIVE_PROC": str(self.proc),
                "AP_ARCHIVE_NOW": "2026-12-11T14:00:00Z",
                "AP_ARCHIVE_RECORD": "0",
                "AP_DRILL_SHM_BASE": str(self.shm),
            }
        )
        if extra:
            env.update(extra)
        return env

    def _upload_verified(self, now="2026-12-11T14:00:00Z"):
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "upload", "session-records"],
            env=self._env({"AP_ARCHIVE_NOW": now}),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        rec = json.loads(done.stdout)
        self.assertEqual(rec["state"], "verified")
        return rec["id"]

    def _last_state(self, rid):
        state = None
        for line in (self.state / "log.jsonl").read_text(encoding="utf-8").splitlines():
            rec = json.loads(line)
            if rec.get("id") == rid:
                state = rec.get("state")
        return state

    def _wait_for_file(self, path, proc, timeout=20.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            if path.is_file() and path.stat().st_size > 0:
                return
            if proc.poll() is not None:
                out, err = proc.communicate(timeout=5)
                self.fail(f"process exited early ({proc.returncode}) before {path}: stdout={out!r} stderr={err!r}")
            time.sleep(0.05)
        proc.kill()
        out, err = proc.communicate(timeout=5)
        self.fail(
            f"timed out waiting for marker {path}; shm={list(self.shm.iterdir())} "
            f"calls={self.calls.read_text(encoding='utf-8')!r} stdout={out!r} stderr={err!r}"
        )

    # spec: specs/ap/archive.md#R1
    # spec: specs/ap/archive.md#R21
    # spec: specs/ap/archive.md#R47
    def test_prove_fetches_pinned_version_and_marks_restorable(self):
        rid = self._upload_verified()
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env(),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertEqual(done.stderr, "")
        rec = json.loads(done.stdout)
        self.assertEqual(rec["state"], "restorable")
        self.assertEqual(self._last_state(rid), "restorable")
        self.assertNotIn("CANARY_GCLOUD_STDERR_SECRET", done.stdout + done.stderr)
        self.assertNotIn("PRIVATE KEY", done.stdout + done.stderr)
        gcloud_lines = [l for l in self.calls.read_text(encoding="utf-8").splitlines() if l.startswith("gcloud ")]
        self.assertEqual(
            gcloud_lines,
            ["gcloud secrets versions access 1 --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46"],
        )
        self.assertEqual(list(self.shm.iterdir()), [])

    # spec: specs/ap/archive.md#R21
    def test_prove_refuses_unpinned_latest_version(self):
        rid = self._upload_verified()
        self.calls.write_text("", encoding="utf-8")
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env({"AP_DRILL_VERSION": "latest"}),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(done.returncode, 2)
        self.assertEqual(done.stdout, "")
        self.assertEqual(done.stderr.strip(), '{"error":{"code":"usage"}}')
        self.assertEqual(self.calls.read_text(encoding="utf-8"), "")
        self.assertEqual(list(self.shm.iterdir()), [])

    # spec: specs/ap/archive.md#R21
    # spec: specs/ap/archive.md#R47
    def test_prove_cleans_up_on_signals_during_fetch_and_decrypt(self):
        rid = self._upload_verified()
        # 1. SIGTERM while gcloud is fetching the key.
        fetch_marker = self.tmp / "gcloud-ready"
        proc = subprocess.Popen(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env({"GCLOUD_WAIT_MARKER": str(fetch_marker)}),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
        )
        self._wait_for_file(fetch_marker, proc)
        proc.send_signal(signal.SIGTERM)
        proc.communicate(timeout=20)
        self.assertEqual(proc.returncode, 143)
        self.assertEqual(list(self.shm.iterdir()), [])
        self.assertEqual(self._last_state(rid), "verified")

        # 2. SIGTERM and SIGHUP while rclone cat | gpg --decrypt is active (after key import).
        for sig, expected_rc in ((signal.SIGTERM, 143), (signal.SIGHUP, 129)):
            dec_marker = self.tmp / f"rclone-ready-{sig.value}"
            proc = subprocess.Popen(
                [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
                env=self._env({"RCLONE_WAIT_MARKER": str(dec_marker)}),
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
                text=True,
            )
            self._wait_for_file(dec_marker, proc)
            proc.send_signal(sig)
            proc.communicate(timeout=20)
            self.assertEqual(proc.returncode, expected_rc)
            self.assertEqual(list(self.shm.iterdir()), [])
            self.assertEqual(self._last_state(rid), "verified")

    # spec: specs/ap/archive.md#R21
    # spec: specs/ap/archive.md#R47
    def test_prove_cleans_up_on_gcloud_failure_and_wrong_key(self):
        rid = self._upload_verified()
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env({"GCLOUD_FAIL": "1"}),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(done.returncode, 3)
        self.assertEqual(done.stderr.strip(), '{"error":{"code":"stream_failed"}}')
        self.assertEqual(json.loads(done.stdout)["state"], "verified")
        self.assertEqual(list(self.shm.iterdir()), [])

        _, other_secret = self._generate_keypair("prove-b")
        done2 = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env({"GCLOUD_KEY_PATH": str(other_secret)}),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(done2.returncode, 3)
        self.assertEqual(done2.stderr.strip(), '{"error":{"code":"stream_failed"}}')
        self.assertEqual(json.loads(done2.stdout)["state"], "verified")
        self.assertEqual(list(self.shm.iterdir()), [])

    # spec: specs/ap/archive.md#R47
    def test_remove_home_completes_when_signal_arrives_during_rmtree(self):
        mod = load("ap-archive")
        home = self.shm / "ap-archive-prove.sigtest"
        home.mkdir(mode=0o700)
        (home / "secring.gpg").write_bytes(b"secret")
        real_rmtree = shutil.rmtree
        sent = {"done": False}

        def rmtree_with_signal(path, *args, **kwargs):
            if not sent["done"]:
                sent["done"] = True
                os.kill(os.getpid(), signal.SIGTERM)
            return real_rmtree(path, *args, **kwargs)

        prev = signal.getsignal(signal.SIGTERM)
        signal.signal(signal.SIGTERM, mod._on_signal)
        try:
            with mock.patch.object(mod.shutil, "rmtree", side_effect=rmtree_with_signal):
                with self.assertRaises(SystemExit) as ctx:
                    mod.remove_home(str(home))
                self.assertEqual(ctx.exception.code, 128 + signal.SIGTERM)
        finally:
            signal.signal(signal.SIGTERM, prev)
        self.assertFalse(home.exists(), "signal during cleanup left GnuPG home behind")

    # spec: specs/ap/archive.md#R47
    def test_prove_sweeps_stale_prove_shm_dirs_under_lock(self):
        rid = self._upload_verified()
        stale = self.shm / "ap-archive-prove.stale99"
        stale.mkdir(mode=0o700)
        (stale / "key.asc").write_text("stale key\n", encoding="utf-8")
        unrelated = self.shm / "ap-archive.other"
        unrelated.mkdir(mode=0o700)
        done = subprocess.run(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env(),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(done.returncode, 0, done.stderr)
        self.assertFalse(stale.exists(), "stale prove directory was not swept")
        self.assertTrue(unrelated.exists(), "unrelated ap-archive directory was touched")

    # spec: specs/ap/archive.md#R47
    def test_nohup_ignored_sighup_is_preserved(self):
        rid = self._upload_verified()
        marker = self.tmp / "nohup-ready"
        go_file = self.tmp / "nohup-go"
        proc = subprocess.Popen(
            [sys.executable, "-I", "-B", str(AP_ARCHIVE), "prove", rid],
            env=self._env({"GCLOUD_WAIT_MARKER": str(marker), "GCLOUD_GO_FILE": str(go_file)}),
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            preexec_fn=lambda: signal.signal(signal.SIGHUP, signal.SIG_IGN),
        )
        try:
            self._wait_for_file(marker, proc)
            proc.send_signal(signal.SIGHUP)
            time.sleep(0.2)
            self.assertIsNone(proc.poll(), "ap-archive exited on SIGHUP despite inherited SIG_IGN")
            go_file.write_text("go\n", encoding="utf-8")
            out, err = proc.communicate(timeout=30)
        finally:
            if proc.poll() is None:
                proc.kill()
            proc.wait(timeout=5)
            if proc.stdout:
                proc.stdout.close()
            if proc.stderr:
                proc.stderr.close()
        self.assertEqual(proc.returncode, 0, err)
        self.assertEqual(json.loads(out)["state"], "restorable")
        self.assertEqual(list(self.shm.iterdir()), [])


if __name__ == "__main__":
    unittest.main()
