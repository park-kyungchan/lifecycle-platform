#!/usr/bin/env python3
"""Offline unit tests for:
- scripts/restore-drill.sh (monthly backup restore drill with fake rclone, fake gcloud, fake ont,
  and a real throwaway gpg key; no network)
- scripts/ap-disk-series (daily disk usage series with bounded du -x and df -B1)
- deploy/ap-restore-drill{,-academy}.{service,timer}, deploy/ap-disk-series.{service,timer}, and deploy/README.md
"""
import datetime as dt
import fcntl
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import signal
import sqlite3
import stat
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DRILL_SCRIPT = REPO_ROOT / "scripts" / "restore-drill.sh"
DISK_SCRIPT = REPO_ROOT / "scripts" / "ap-disk-series"
DEPLOY_DIR = REPO_ROOT / "deploy"
DEPLOY_README = DEPLOY_DIR / "README.md"

KEY_FINGERPRINT = "D65227C97FD4CD808899A871F4D5746C67C55FDA"
SECRET_NAME = "vps-store-backup-key-2026-12"
PROJECT_ID = "project-7a7ef156-6ea9-43dd-a46"


def write_exec(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    os.chmod(path, 0o755)


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with open(path, "rb") as handle:
        for chunk in iter(lambda: handle.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def make_work_db(path: Path, heads: int = 3, history: int = 5, action_log: int = 4) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    con = sqlite3.connect(str(path))
    try:
        con.execute("CREATE TABLE heads (id INTEGER PRIMARY KEY, val TEXT)")
        con.execute("CREATE TABLE history (id INTEGER PRIMARY KEY, val TEXT)")
        con.execute("CREATE TABLE action_log (id INTEGER PRIMARY KEY, val TEXT)")
        con.executemany("INSERT INTO heads(val) VALUES (?)", [(f"h{i}",) for i in range(heads)])
        con.executemany("INSERT INTO history(val) VALUES (?)", [(f"r{i}",) for i in range(history)])
        con.executemany("INSERT INTO action_log(val) VALUES (?)", [(f"a{i}",) for i in range(action_log)])
        con.commit()
    finally:
        con.close()


def fresh_stamp(hours_ago: float = 1.0, seconds_ago: float = 0.0) -> str:
    ts = dt.datetime.now(dt.timezone.utc) - dt.timedelta(hours=hours_ago, seconds=seconds_ago)
    return ts.strftime("%Y%m%dT%H%M%SZ")


def make_live_copy_tar(path: Path, members: dict[str, bytes] | None = None) -> Path:
    import io
    import tarfile

    if members is None:
        members = {
            "RESTORE.txt": b"restore instructions\n",
            "archive-state/log.jsonl": b"{}\n",
            "host-state/etc/gitconfig": b"[core]\n",
            "work/ws-secret/LEAK_PATH.txt": b"LEAK_BODY_SENTINEL\n",
        }
    with tarfile.open(path, "w:gz") as tf:
        for name, data in members.items():
            ti = tarfile.TarInfo(name=name)
            ti.size = len(data)
            ti.mode = 0o600
            tf.addfile(ti, io.BytesIO(data))
    return path


def clean_gpg_env() -> dict[str, str]:
    env = dict(os.environ)
    for var in ("GNUPGHOME", "GPG_AGENT_INFO", "GPG_TTY", "DISPLAY", "DBUS_SESSION_BUS_ADDRESS"):
        env.pop(var, None)
    return env


class TestRestoreDrill(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.gpg_bin = shutil.which("gpg")
        if not cls.gpg_bin:
            raise unittest.SkipTest("gpg not available on PATH")
        # Short path under /tmp so gpg-agent's Unix socket stays well within sun_path (108 bytes).
        cls.gpg_home = Path(tempfile.mkdtemp(prefix="drlgpg.", dir="/tmp"))
        os.chmod(cls.gpg_home, 0o700)
        gpg_env = clean_gpg_env()
        gpg_env["GNUPGHOME"] = str(cls.gpg_home)
        base_cmd = [
            cls.gpg_bin,
            "--homedir",
            str(cls.gpg_home),
            "--batch",
            "--no-tty",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
        ]
        gen = subprocess.run(
            base_cmd + ["--quick-generate-key", "drill-test@example.invalid", "default", "default", "never"],
            env=gpg_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if gen.returncode != 0:
            raise RuntimeError(f"failed to generate throwaway gpg key: {gen.stderr}")
        pub = subprocess.run(base_cmd + ["--armor", "--export"], env=gpg_env, capture_output=True, check=True)
        sec = subprocess.run(
            base_cmd + ["--armor", "--export-secret-keys"], env=gpg_env, capture_output=True, check=True
        )
        cls.pub_asc = cls.gpg_home / "recipient.asc"
        cls.sec_asc = cls.gpg_home / "secret.asc"
        cls.pub_asc.write_bytes(pub.stdout)
        cls.sec_asc.write_bytes(sec.stdout)
        os.chmod(cls.sec_asc, 0o600)
        # Public-key encryption below needs no gpg-agent; shut down the setup agent right away.
        subprocess.run(
            ["gpgconf", "--homedir", str(cls.gpg_home), "--kill", "all"],
            env=gpg_env,
            capture_output=True,
            check=False,
        )

    @classmethod
    def tearDownClass(cls) -> None:
        if getattr(cls, "gpg_home", None) and cls.gpg_home.exists():
            subprocess.run(
                ["gpgconf", "--homedir", str(cls.gpg_home), "--kill", "all"],
                capture_output=True,
                check=False,
            )
            shutil.rmtree(cls.gpg_home, ignore_errors=True)

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="test-restore-drill-"))
        self.shm_base = Path(tempfile.mkdtemp(prefix="drlshm.", dir="/dev/shm"))
        os.chmod(self.shm_base, 0o700)
        self.fake_bin = self.tmp / "bin"
        self.fake_bin.mkdir()
        self.remote_dir = self.tmp / "remote" / "r" / "enc"
        self.remote_dir.mkdir(parents=True)
        self.live_dir = self.tmp / "remote" / "r" / "vps-live-copy-enc"
        self.live_dir.mkdir(parents=True)
        self.store_dir = self.tmp / "store"
        self.store_dir.mkdir()
        self.calls_log = self.tmp / "calls.log"
        self.ont_body_log = self.tmp / "ont_body.json"
        self.ont_env_log = self.tmp / "ont_env.txt"
        self.cfg_path = self.tmp / "backup.json"
        self.cfg_path.write_text(
            json.dumps({"store": str(self.store_dir), "remote": "r:enc"}),
            encoding="utf-8",
        )

        # Fake rclone serving r:enc from self.remote_dir and printing decoy secrets to test suppression.
        write_exec(
            self.fake_bin / "rclone",
            """#!/usr/bin/env bash
set -euo pipefail
verb=$1
echo "rclone $*" >> "$TEST_CALLS_LOG"
dir() { printf '%s/remote/%s' "$TEST_TMP" "${1/:/\\/}"; }
case "$verb" in
  lsf)
    [ -z "${FAKE_RCLONE_FAIL_LSF:-}" ] || { echo "DECOY_RCLONE_SECRET" >&2; exit 1; }
    target=$(dir "$2")
    if [[ "$*" == *"--format hsp"* ]]; then
      python3 -I - "$target" <<'PY'
import hashlib, os, sys
d = sys.argv[1]
if not os.path.isdir(d):
    sys.exit(1)
for n in sorted(os.listdir(d)):
    p = os.path.join(d, n)
    if os.path.isfile(p):
        with open(p, "rb") as f:
            h = hashlib.file_digest(f, "md5").hexdigest()
        print(f"{h};{os.path.getsize(p)};{n}")
PY
    else
      ls -1 "$target"
    fi
    ;;
  copyto)
    echo "DECOY_RCLONE_SECRET"
    echo "DECOY_RCLONE_SECRET" >&2
    [ -z "${FAKE_RCLONE_FAIL_COPY:-}" ] || exit 1
    src=$(dir "${2%/*}")/${2##*/}
    cp "$src" "$3"
    if [ -n "${FAKE_RCLONE_CUT_LIVE:-}" ] && [[ "$2" == *"vps-live-copy-enc"* ]]; then
      truncate -s 10 "$3"
    fi
    ;;
  *)
    exit 9
    ;;
esac
""",
        )

        # Fake gcloud returning the throwaway armored secret key from self.sec_asc.
        write_exec(
            self.fake_bin / "gcloud",
            """#!/usr/bin/env bash
set -euo pipefail
echo "gcloud $*" >> "$TEST_CALLS_LOG"
echo "DECOY_GCLOUD_TOKEN" >&2
[ -z "${FAKE_GCLOUD_FAIL:-}" ] || exit 1
[ "$1" = "secrets" ] && [ "$2" = "versions" ] && [ "$3" = "access" ] && [ "$4" = "latest" ] || exit 9
cat "$TEST_SECRET_KEY_FILE"
""",
        )

        # Fake ont recording stdin JSON and env vars.
        write_exec(
            self.fake_bin / "ont",
            """#!/usr/bin/env bash
set -euo pipefail
echo "ont $*" >> "$TEST_CALLS_LOG"
printf 'ONT_ROLE=%s\nONT_AGENT=%s\n' "${ONT_ROLE:-}" "${ONT_AGENT:-}" > "$TEST_ONT_ENV_LOG"
cat > "$TEST_ONT_BODY_LOG"
if [ -n "${FAKE_ONT_FAIL:-}" ]; then
  echo '{"status":"refused","code":"not_granted"}'
  exit 1
fi
echo '{"status":"ok","result":{"outcome":"applied"}}'
""",
        )

    def tearDown(self) -> None:
        shutil.rmtree(self.shm_base, ignore_errors=True)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def make_live_copy(
        self,
        hours_ago: float = 1.0,
        seconds_ago: float = 0.0,
        members: dict[str, bytes] | None = None,
        sha_override: str | None = None,
        raw_plain: bytes | None = None,
    ) -> str:
        plain = self.tmp / "live-copy.tar.gz"
        if raw_plain is None:
            make_live_copy_tar(plain, members)
        else:
            plain.write_bytes(raw_plain)
        sha = sha_override if sha_override is not None else sha256_file(plain)[:12]
        name = f"live-copy-{fresh_stamp(hours_ago=hours_ago, seconds_ago=seconds_ago)}-{sha}.tar.gz.gpg"
        self.live_dir.mkdir(parents=True, exist_ok=True)
        enc_home = self.tmp / "enc-gnupg"
        enc_home.mkdir(mode=0o700, exist_ok=True)
        os.chmod(enc_home, 0o700)
        env = clean_gpg_env()
        env["GNUPGHOME"] = str(enc_home)
        proc = subprocess.run(
            [
                self.gpg_bin, "--batch", "--no-tty", "--no-autostart", "--quiet",
                "--ignore-time-conflict", "--ignore-valid-from",
                "--encrypt", "--recipient-file", str(self.pub_asc),
                "--output", str(self.live_dir / name), "--", str(plain),
            ],
            env=env, capture_output=True, text=True, check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        return name

    def make_db_for_live_copy_tests(self) -> None:
        db = self.tmp / "lc-work.sqlite"
        make_work_db(db, heads=2, history=3, action_log=1)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha256_file(db)[:12]}.sqlite.gpg")

    def assert_no_live_copy_leaks(self, text: str) -> None:
        for secret in ("LEAK_PATH", "LEAK_BODY_SENTINEL", "ws-secret", "RESTORE.txt", "archive-state/log.jsonl", "host-state/"):
            self.assertNotIn(secret, text)

    def assert_db_ok_live_failed(self, proc: subprocess.CompletedProcess, code: str, reason: str | None = None) -> dict:
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        self.assert_no_live_copy_leaks(proc.stdout + proc.stderr)
        self.assertEqual(self.shm_drill_dirs(), set())
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], code)
        self.assertEqual(summary["integrity"], "ok")
        self.assertTrue(summary["eval_run_recorded"])
        ont_body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(ont_body["parameters"]["passed"], 1)
        self.assertEqual(ont_body["parameters"]["failed"], 0)
        self.assertEqual(ont_body["parameters"]["score_bps"], 10000)
        lc = summary["live_copy"]
        self.assertFalse(lc["ok"])
        self.assertEqual(lc["code"], code)
        if reason is not None:
            self.assertEqual(lc["reason"], reason)
        return lc

    def encrypt_to_remote(self, plain: Path, remote_name: str) -> Path:
        dst = self.remote_dir / remote_name
        enc_home = self.tmp / "enc-gnupg"
        enc_home.mkdir(mode=0o700, exist_ok=True)
        os.chmod(enc_home, 0o700)
        env = clean_gpg_env()
        env["GNUPGHOME"] = str(enc_home)
        proc = subprocess.run(
            [
                self.gpg_bin,
                "--batch",
                "--no-tty",
                "--no-autostart",
                "--quiet",
                "--ignore-time-conflict",
                "--ignore-valid-from",
                "--encrypt",
                "--recipient-file",
                str(self.pub_asc),
                "--output",
                str(dst),
                "--",
                str(plain),
            ],
            env=env,
            check=False,
            capture_output=True,
            text=True,
        )
        self.assertEqual(proc.returncode, 0, msg=f"gpg encrypt failed: out={proc.stdout} err={proc.stderr}")
        return dst

    def run_drill(self, extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
        env = clean_gpg_env()
        env["PATH"] = f"{self.fake_bin}:{env.get('PATH', '')}"
        env["AP_BACKUP_CONFIG"] = str(self.cfg_path)
        env["AP_DRILL_SHM_BASE"] = str(self.shm_base)
        env["ONT_ROLE"] = "measure"
        env["TEST_TMP"] = str(self.tmp)
        env["TEST_CALLS_LOG"] = str(self.calls_log)
        env["TEST_SECRET_KEY_FILE"] = str(self.sec_asc)
        env["TEST_ONT_BODY_LOG"] = str(self.ont_body_log)
        env["TEST_ONT_ENV_LOG"] = str(self.ont_env_log)
        env["AP_PG_DIR"] = str(self.tmp / "pg")  # absent: never the lock of the host's own drill
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["bash", str(DRILL_SCRIPT)],
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )

    def shm_drill_dirs(self, base: Path | None = None) -> set[str]:
        target = base if base is not None else self.shm_base
        return {p.name for p in target.glob("ap-restore-drill.*")}

    def test_happy_path_with_matching_local_backup(self) -> None:
        old_db = self.tmp / "old.sqlite"
        make_work_db(old_db, heads=1, history=1, action_log=1)
        old_sha = sha256_file(old_db)
        old_stamp = fresh_stamp(hours_ago=25)
        new_stamp = fresh_stamp(hours_ago=1)
        self.encrypt_to_remote(old_db, f"work-{old_stamp}-{old_sha[:12]}.sqlite.gpg")
        (self.remote_dir / "notes.txt").write_text("ignore me\n", encoding="utf-8")

        new_db = self.tmp / "new.sqlite"
        make_work_db(new_db, heads=3, history=5, action_log=4)
        new_sha = sha256_file(new_db)
        newest_name = f"work-{new_stamp}-{new_sha[:12]}.sqlite.gpg"
        self.encrypt_to_remote(new_db, newest_name)

        local_backup = self.store_dir / "backup" / f"work-{new_stamp}.sqlite"
        local_backup.parent.mkdir(parents=True, exist_ok=True)
        shutil.copy2(new_db, local_backup)
        self.make_live_copy()

        before_shm = self.shm_drill_dirs()
        proc = self.run_drill()
        after_shm = self.shm_drill_dirs()

        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        self.assertEqual(after_shm - before_shm, set(), "ephemeral /dev/shm dir must be removed on exit")
        self.assertNotIn("DECOY_RCLONE_SECRET", proc.stdout + proc.stderr)
        self.assertNotIn("DECOY_GCLOUD_TOKEN", proc.stdout + proc.stderr)
        self.assertNotIn("BEGIN PGP PRIVATE KEY BLOCK", proc.stdout + proc.stderr)

        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "ok")
        self.assertIsNone(summary["code"])
        self.assertEqual(summary["remote_file"], newest_name)
        self.assertEqual(summary["sha256_prefix"], new_sha[:12])
        self.assertEqual(summary["integrity"], "ok")
        self.assertEqual(summary["counts"], {"heads": 3, "history": 5, "action_log": 4})
        self.assertEqual(summary["local_backup"], f"work-{new_stamp}.sqlite")
        self.assertTrue(summary["local_sha_match"])
        self.assertEqual(summary["local_counts"], {"heads": 3, "history": 5, "action_log": 4})
        self.assertTrue(summary["eval_run_recorded"])

        ont_body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(ont_body["action_type"], "record_eval_run")
        self.assertEqual(ont_body["role"], "measure")
        self.assertEqual(ont_body["parameters"]["suite"], "backup-restore-drill")
        self.assertEqual(ont_body["parameters"]["effort"], "deterministic")
        self.assertEqual(ont_body["parameters"]["passed"], 1)
        self.assertEqual(ont_body["parameters"]["failed"], 0)
        self.assertEqual(ont_body["parameters"]["stopped"], 0)
        self.assertEqual(ont_body["parameters"]["score_bps"], 10000)
        self.assertEqual(ont_body["parameters"]["cost_usd_micros"], 0)
        # ONT_ROLE and ONT_AGENT are stripped from ont subprocess env so body role governs.
        self.assertEqual(self.ont_env_log.read_text(encoding="utf-8"), "ONT_ROLE=\nONT_AGENT=\n")
        calls = self.calls_log.read_text(encoding="utf-8")
        self.assertIn(f"--secret {SECRET_NAME} --project {PROJECT_ID}", calls)

    def test_the_domain_and_the_store_of_the_record_are_settings(self) -> None:
        """The Academy's SQLite store: its own names on the remote, and a record in the store of the work."""
        db = self.tmp / "academy.sqlite"
        make_work_db(db, heads=3, history=5, action_log=4)
        sha = sha256_file(db)
        s1, s2, s3 = fresh_stamp(hours_ago=3), fresh_stamp(hours_ago=2), fresh_stamp(hours_ago=1)
        name = f"academy_memory-{s1}-{sha[:12]}.sqlite.gpg"
        self.encrypt_to_remote(db, name)
        self.encrypt_to_remote(db, f"academy_read-{s2}-{sha[:12]}.sqlite.gpg")
        self.encrypt_to_remote(db, f"work-{s3}-{sha[:12]}.sqlite.gpg")
        local = self.store_dir / "backup" / f"academy_memory-{s1}.sqlite"
        local.parent.mkdir()
        shutil.copy2(db, local)
        shutil.rmtree(self.live_dir)

        proc = self.run_drill({"AP_DRILL_DOMAIN": "academy_memory", "AP_DRILL_RECORD_STORE": "/invented/work"})
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual((summary["remote_file"], summary["local_backup"], summary["local_sha_match"]), (name, local.name, True))
        self.assertNotIn("live_copy", summary)
        self.assertNotIn("vps-live-copy-enc", self.calls_log.read_text(encoding="utf-8"))
        self.assertIn("ont --store /invented/work action apply", self.calls_log.read_text(encoding="utf-8"))
        body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(body["parameters"]["target_model"], "academy_memory-sqlite")

        self.calls_log.unlink()
        proc = self.run_drill({"AP_DRILL_DOMAIN": ".*"})
        self.assertEqual(proc.returncode, 2)
        self.assertFalse(self.calls_log.exists(), "refused before any call")

    def test_happy_path_without_local_backup(self) -> None:
        db = self.tmp / "only-remote.sqlite"
        make_work_db(db, heads=2, history=2, action_log=2)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")
        self.make_live_copy()

        proc = self.run_drill()
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "ok")
        self.assertIsNone(summary["local_backup"])
        self.assertIsNone(summary["local_sha_match"])
        self.assertEqual(summary["counts"], {"heads": 2, "history": 2, "action_log": 2})
        self.assertTrue(summary["eval_run_recorded"])

    def test_sha_prefix_mismatch_fails_records_and_cleans_shm(self) -> None:
        db = self.tmp / "bad-prefix.sqlite"
        make_work_db(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-000000000000.sqlite.gpg")

        before_shm = self.shm_drill_dirs()
        proc = self.run_drill()
        after_shm = self.shm_drill_dirs()

        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(after_shm - before_shm, set())
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "sha_prefix_mismatch")
        self.assertTrue(summary["eval_run_recorded"])

        ont_body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(ont_body["parameters"]["passed"], 0)
        self.assertEqual(ont_body["parameters"]["failed"], 1)
        self.assertEqual(ont_body["parameters"]["score_bps"], 0)

    def test_corrupt_sqlite_fails_and_cleans_shm(self) -> None:
        bad = self.tmp / "corrupt.sqlite"
        bad.write_bytes(b"not a valid sqlite database at all")
        sha = sha256_file(bad)
        self.encrypt_to_remote(bad, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")

        before_shm = self.shm_drill_dirs()
        proc = self.run_drill()
        after_shm = self.shm_drill_dirs()

        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(after_shm - before_shm, set())
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertIn(summary["code"], ("sqlite_inspect_failed", "integrity_failed"))
        self.assertTrue(summary["eval_run_recorded"])

    def test_gcloud_failure_exits_nonzero_and_cleans_shm(self) -> None:
        db = self.tmp / "ok.sqlite"
        make_work_db(db)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")

        before_shm = self.shm_drill_dirs()
        proc = self.run_drill({"FAKE_GCLOUD_FAIL": "1"})
        after_shm = self.shm_drill_dirs()

        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(after_shm - before_shm, set())
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "key_import_failed")
        self.assertTrue(summary["eval_run_recorded"])

    def test_ont_record_failure_exits_nonzero(self) -> None:
        db = self.tmp / "ok.sqlite"
        make_work_db(db)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")
        self.make_live_copy()

        proc = self.run_drill({"FAKE_ONT_FAIL": "1"})
        self.assertNotEqual(proc.returncode, 0)
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "record_eval_failed")
        self.assertFalse(summary["eval_run_recorded"])

    def test_missing_remote_in_config_refuses_exit_2(self) -> None:
        self.cfg_path.write_text(json.dumps({"store": str(self.store_dir)}), encoding="utf-8")
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 2)

    def test_stale_shm_dirs_swept_at_startup(self) -> None:
        db = self.tmp / "ok.sqlite"
        make_work_db(db)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")
        self.make_live_copy()

        stale_dir = Path(tempfile.mkdtemp(prefix="ap-restore-drill.", dir=str(self.shm_base)))
        os.chmod(stale_dir, 0o700)
        key_dir = stale_dir / "gnupg" / "private-keys-v1.d"
        key_dir.mkdir(parents=True)
        (key_dir / "stale.key").write_text("stale-key-material\n", encoding="utf-8")
        try:
            proc = self.run_drill()
            self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
            self.assertFalse(stale_dir.exists(), "stale ap-restore-drill.* dir under shm base must be swept at startup")
            self.assertEqual(self.shm_drill_dirs(), set())
        finally:
            shutil.rmtree(stale_dir, ignore_errors=True)

    def test_sigterm_during_decryption_cleans_shm(self) -> None:
        db = self.tmp / "ok.sqlite"
        make_work_db(db)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")

        ready_file = self.tmp / "decrypt_ready.txt"
        write_exec(
            self.fake_bin / "gpg",
            f"""#!/usr/bin/env bash
for arg in "$@"; do
  if [ "$arg" = "--decrypt" ]; then
    printf '%s\\n' "${{GNUPGHOME:-}}" > "$TEST_DECRYPT_READY"
    exec sleep 30
  fi
done
exec "{self.gpg_bin}" "$@"
""",
        )

        env = clean_gpg_env()
        env["PATH"] = f"{self.fake_bin}:{env.get('PATH', '')}"
        env["AP_BACKUP_CONFIG"] = str(self.cfg_path)
        env["AP_DRILL_SHM_BASE"] = str(self.shm_base)
        env["ONT_ROLE"] = "measure"
        env["TEST_TMP"] = str(self.tmp)
        env["TEST_CALLS_LOG"] = str(self.calls_log)
        env["TEST_SECRET_KEY_FILE"] = str(self.sec_asc)
        env["TEST_ONT_BODY_LOG"] = str(self.ont_body_log)
        env["TEST_ONT_ENV_LOG"] = str(self.ont_env_log)
        env["TEST_DECRYPT_READY"] = str(ready_file)

        before_shm = self.shm_drill_dirs()
        proc = subprocess.Popen(
            ["bash", str(DRILL_SCRIPT)],
            env=env,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        gnupg_path: Path | None = None
        try:
            deadline = time.monotonic() + 45.0
            while time.monotonic() < deadline:
                if ready_file.is_file() and ready_file.read_text(encoding="utf-8").strip():
                    break
                if proc.poll() is not None:
                    out, err = proc.communicate(timeout=5)
                    self.fail(f"drill exited before decryption stage: rc={proc.returncode} out={out} err={err}")
                time.sleep(0.05)
            else:
                self.fail("timed out waiting for fake gpg --decrypt stage")

            gnupg_path = Path(ready_file.read_text(encoding="utf-8").strip())
            work_path = gnupg_path.parent
            self.assertEqual(work_path.parent, self.shm_base)
            self.assertTrue(work_path.name.startswith("ap-restore-drill."))
            self.assertTrue(gnupg_path.is_dir(), "ephemeral GNUPGHOME should exist while decrypting")
            self.assertFalse(
                (gnupg_path / "gpg-agent.conf").exists(),
                "restore-drill.sh must not write gpg-agent.conf (disable-scdaemon triggers GnuPG 2.4.8 Bad secret key at len 38/54)",
            )

            os.killpg(proc.pid, signal.SIGTERM)
            proc.communicate(timeout=10)
            self.assertNotEqual(proc.returncode, 0)
            self.assertFalse(work_path.exists(), "ephemeral shm dir must be removed on SIGTERM")
            self.assertEqual(self.shm_drill_dirs() - before_shm, set())
        finally:
            if proc.poll() is None:
                try:
                    os.killpg(proc.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                proc.wait(timeout=5)
            if gnupg_path is not None:
                shutil.rmtree(gnupg_path.parent, ignore_errors=True)

    def test_concurrent_drill_in_separate_shm_base_does_not_delete_live_run(self) -> None:
        db = self.tmp / "ok.sqlite"
        make_work_db(db)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")
        self.make_live_copy()

        # Same path length as setUp's base ("drlshm."): GnuPG 2.4.8 (CI's ubuntu-latest) answers
        # "Bad secret key" for some GNUPGHOME path lengths (40-52 and 55 fail; 30-39, 53, 54 pass).
        shm_base_a = Path(tempfile.mkdtemp(prefix="drlshn.", dir="/dev/shm"))
        os.chmod(shm_base_a, 0o700)
        ready_file = self.tmp / "drill_a_ready.txt"
        release_file = self.tmp / "drill_a_release.txt"
        write_exec(
            self.fake_bin / "gpg",
            f"""#!/usr/bin/env bash
if [ -n "${{TEST_DECRYPT_GATE:-}}" ]; then
  for arg in "$@"; do
    if [ "$arg" = "--decrypt" ]; then
      printf '%s\\n' "${{GNUPGHOME:-}}" > "$TEST_DECRYPT_READY"
      for _ in $(seq 1 1200); do
        [ -f "$TEST_DECRYPT_RELEASE" ] && break
        sleep 0.05
      done
    fi
  done
fi
exec "{self.gpg_bin}" "$@"
""",
        )

        env_a = clean_gpg_env()
        env_a["PATH"] = f"{self.fake_bin}:{env_a.get('PATH', '')}"
        env_a["AP_BACKUP_CONFIG"] = str(self.cfg_path)
        env_a["AP_DRILL_SHM_BASE"] = str(shm_base_a)
        env_a["ONT_ROLE"] = "measure"
        env_a["TEST_TMP"] = str(self.tmp)
        env_a["TEST_CALLS_LOG"] = str(self.calls_log)
        env_a["TEST_SECRET_KEY_FILE"] = str(self.sec_asc)
        env_a["TEST_ONT_BODY_LOG"] = str(self.ont_body_log)
        env_a["TEST_ONT_ENV_LOG"] = str(self.ont_env_log)
        env_a["TEST_DECRYPT_GATE"] = "1"
        env_a["TEST_DECRYPT_READY"] = str(ready_file)
        env_a["TEST_DECRYPT_RELEASE"] = str(release_file)

        proc_a = subprocess.Popen(
            ["bash", str(DRILL_SCRIPT)],
            env=env_a,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 45.0
            while time.monotonic() < deadline:
                if ready_file.is_file() and ready_file.read_text(encoding="utf-8").strip():
                    break
                if proc_a.poll() is not None:
                    out_a, err_a = proc_a.communicate(timeout=5)
                    self.fail(f"drill A exited early: rc={proc_a.returncode} out={out_a} err={err_a}")
                time.sleep(0.05)
            else:
                self.fail("timed out waiting for drill A to reach decryption stage")

            work_a = Path(ready_file.read_text(encoding="utf-8").strip()).parent
            self.assertEqual(work_a.parent, shm_base_a)
            self.assertTrue(work_a.is_dir())

            # Drill B runs concurrently in its own private shm base (self.shm_base).
            proc_b = self.run_drill()
            self.assertEqual(proc_b.returncode, 0, msg=f"drill B failed: out={proc_b.stdout} err={proc_b.stderr}")
            self.assertEqual(json.loads(proc_b.stdout.strip())["status"], "ok")
            self.assertTrue(work_a.is_dir(), "drill B's sweep must not remove drill A's live work directory")

            # Release drill A so it finishes decrypting and completes cleanly.
            release_file.write_text("go\n", encoding="utf-8")
            out_a, err_a = proc_a.communicate(timeout=60)
            self.assertEqual(proc_a.returncode, 0, msg=f"drill A failed: out={out_a} err={err_a}")
            summary_a = json.loads(out_a.strip())
            self.assertEqual(summary_a["status"], "ok")
            self.assertEqual(self.shm_drill_dirs(shm_base_a), set())
            self.assertEqual(self.shm_drill_dirs(self.shm_base), set())
        finally:
            release_file.write_text("go\n", encoding="utf-8")
            if proc_a.poll() is None:
                try:
                    os.killpg(proc_a.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                proc_a.wait(timeout=5)
            shutil.rmtree(shm_base_a, ignore_errors=True)

    # The archive read-back of the drill: segments written by the store's former retention program stay readable.
    def with_archive(self) -> None:
        db = self.tmp / "remote-db.sqlite"
        make_work_db(db, heads=1, history=1, action_log=1)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha256_file(db)[:12]}.sqlite.gpg")
        self.make_live_copy()
        self.archive_dir = self.tmp / "store-archive"
        self.cfg_path.write_text(
            json.dumps({"store": str(self.store_dir), "remote": "r:enc", "archive": str(self.archive_dir)}),
            encoding="utf-8",
        )

    def segment(self, table: str, rows: list[dict], stamp: str = "20261201T041000Z") -> Path:
        """One segment in the written format: gzip, one compact JSON object with sorted keys a line."""
        self.archive_dir.mkdir(exist_ok=True)
        path = self.archive_dir / f"work-archive-{stamp}.{table}.jsonl.gz"
        with gzip.open(path, "wt", encoding="utf-8") as out:
            for row in rows:
                out.write(json.dumps(row, sort_keys=True, separators=(",", ":")) + "\n")
        return path

    def archive_read(self, exit_code: int = 0) -> dict:
        proc = self.run_drill()
        self.assertEqual(proc.returncode, exit_code, proc.stdout + proc.stderr)
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["code"], None if exit_code == 0 else "archive_read_failed")
        return summary["archive_read"]

    def test_an_archived_segment_is_read_back(self) -> None:
        self.with_archive()
        self.segment("history", [{"sequence": 7, "key": "a"}], stamp="20261101T041000Z")
        newest = self.segment("action_edits", [{"action_seq": 3, "ordinal": 0, "history_sequence": 9}])
        self.assertEqual(self.archive_read(), {"state": "read", "table": "action_edits", "key": "3:0"})
        # An empty newest segment is passed over for the next one that holds a row.
        newest.unlink()
        self.segment("fn_calls", [])
        self.assertEqual(self.archive_read(), {"state": "read", "table": "history", "key": "7"})

    def test_a_segment_that_cannot_be_read_fails_the_drill(self) -> None:
        self.with_archive()
        path = self.segment("history", [{"sequence": n, "key": "k" * 100} for n in range(2000)])
        whole = path.read_bytes()
        for label, damaged in (("not gzip", b"not gzip"), ("cut short", whole[: len(whole) // 2])):
            with self.subTest(label=label):
                path.write_bytes(damaged)
                self.assertEqual(self.archive_read(1)["state"], "unreadable_file")
        with self.subTest(label="a row without its key"):
            self.segment("history", [{"key": "a"}])
            self.assertEqual(self.archive_read(1)["state"], "unreadable_file")

    def test_without_a_segment_nothing_is_read(self) -> None:
        self.with_archive()
        self.assertEqual(self.archive_read()["state"], "no_directory")
        self.archive_dir.mkdir()
        self.assertEqual(self.archive_read()["state"], "no_files")

    def test_remote_backup_older_than_26_hours_fails_and_unparseable_stamp_fails(self) -> None:
        db = self.tmp / "old.sqlite"
        make_work_db(db, heads=2, history=2, action_log=2)
        sha = sha256_file(db)
        old_name = f"work-{fresh_stamp(hours_ago=26, seconds_ago=60)}-{sha[:12]}.sqlite.gpg"
        self.encrypt_to_remote(db, old_name)

        proc = self.run_drill()
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "remote_backup_old")
        self.assertEqual(summary["remote_file"], old_name)
        self.assertTrue(summary["eval_run_recorded"])
        calls = self.calls_log.read_text(encoding="utf-8")
        self.assertNotIn("rclone copyto", calls)
        self.assertNotIn("gcloud ", calls)

        for p in self.remote_dir.iterdir():
            p.unlink()
        self.calls_log.unlink()
        bad_name = f"work-20261399T999999Z-{sha[:12]}.sqlite.gpg"
        self.encrypt_to_remote(db, bad_name)
        proc_bad = self.run_drill()
        self.assertEqual(proc_bad.returncode, 1, msg=f"out={proc_bad.stdout} err={proc_bad.stderr}")
        bad_summary = json.loads(proc_bad.stdout.strip())
        self.assertEqual(bad_summary["status"], "failed")
        self.assertEqual(bad_summary["code"], "remote_stamp_invalid")
        self.assertNotIn("rclone copyto", self.calls_log.read_text(encoding="utf-8"))

    def test_remote_backup_in_future_more_than_1_hour_fails(self) -> None:
        db = self.tmp / "future.sqlite"
        make_work_db(db, heads=2, history=2, action_log=2)
        sha = sha256_file(db)
        old_name = f"work-{fresh_stamp(hours_ago=1)}-{sha[:12]}.sqlite.gpg"
        future_name = f"work-{fresh_stamp(hours_ago=-1, seconds_ago=-120)}-{sha[:12]}.sqlite.gpg"
        self.encrypt_to_remote(db, old_name)
        self.encrypt_to_remote(db, future_name)

        proc = self.run_drill()
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "remote_backup_future")
        self.assertEqual(summary["remote_file"], future_name)
        self.assertTrue(summary["eval_run_recorded"])
        calls = self.calls_log.read_text(encoding="utf-8")
        self.assertNotIn("rclone copyto", calls)
        self.assertNotIn("gcloud ", calls)

        for p in self.remote_dir.iterdir():
            p.unlink()
        self.calls_log.unlink()
        near_future = f"work-{fresh_stamp(hours_ago=-0.5)}-{sha[:12]}.sqlite.gpg"
        self.encrypt_to_remote(db, near_future)
        self.make_live_copy()
        proc_ok = self.run_drill()
        self.assertEqual(proc_ok.returncode, 0, msg=f"out={proc_ok.stdout} err={proc_ok.stderr}")
        ok_summary = json.loads(proc_ok.stdout.strip())
        self.assertEqual(ok_summary["status"], "ok")
        self.assertEqual(ok_summary["remote_file"], near_future)

    def test_invalid_shm_base_refuses_exit_2(self) -> None:
        for bad_base in ("", "/", "///", "relative/shm", str(self.tmp / "does-not-exist")):
            proc = self.run_drill({"AP_DRILL_SHM_BASE": bad_base})
            self.assertEqual(proc.returncode, 2, msg=f"expected rc 2 for AP_DRILL_SHM_BASE={bad_base!r}")

    def test_fake_gpg_and_long_shm_base_does_not_require_gpg_connect_agent(self) -> None:
        db = self.tmp / "fakegpg.sqlite"
        make_work_db(db, heads=2, history=3, action_log=1)
        sha = sha256_file(db)
        (self.remote_dir / f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg").write_bytes(
            b"FAKEPGP\n" + db.read_bytes()
        )
        lc_tar = make_live_copy_tar(self.tmp / "fakegpg-lc.tar.gz")
        (self.live_dir / f"live-copy-{fresh_stamp()}-{sha256_file(lc_tar)[:12]}.tar.gz.gpg").write_bytes(
            b"FAKEPGP\n" + lc_tar.read_bytes()
        )
        # Long shm base (>108 bytes so real Unix domain sockets under it would fail sun_path limits).
        long_shm = self.tmp / ("long-shm-base-" + "x" * 95)
        long_shm.mkdir(mode=0o700, parents=True)
        write_exec(
            self.fake_bin / "gpg",
            """#!/usr/bin/env bash
set -euo pipefail
out=""; dec=""; imp=0
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out=$2; shift 2 ;;
    --decrypt) dec=$2; shift 2 ;;
    --import) imp=1; shift ;;
    *) shift ;;
  esac
done
if [ "$imp" = 1 ]; then
  data=$(cat)
  [ -n "$data" ] || exit 2
  exit 0
fi
if [ -n "$dec" ]; then
  if [ -n "$out" ]; then
    tail -c +9 -- "$dec" > "$out"
  else
    tail -c +9 -- "$dec"
  fi
  exit 0
fi
exit 0
""",
        )
        write_exec(self.fake_bin / "gpgconf", "#!/bin/sh\nexit 0\n")
        write_exec(self.fake_bin / "gpg-connect-agent", "#!/bin/sh\nexit 127\n")

        proc = self.run_drill({"AP_DRILL_SHM_BASE": str(long_shm)})
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "ok")
        self.assertIsNone(summary["code"])
        self.assertTrue(summary["live_copy"]["ok"])
        self.assertEqual(self.shm_drill_dirs(long_shm), set())

    def test_live_copy_good_archive_and_no_leaks(self) -> None:
        self.make_db_for_live_copy_tests()
        self.make_live_copy(hours_ago=2.5)
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        self.assert_no_live_copy_leaks(proc.stdout + proc.stderr)
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "ok")
        self.assertIsNone(summary["code"])
        lc = summary["live_copy"]
        self.assertTrue(lc["ok"])
        self.assertEqual(lc["files"], 4)
        self.assertGreater(lc["bytes"], 0)
        self.assertAlmostEqual(lc["age_hours"], 2.5, delta=0.2)
        self.assertEqual(self.shm_drill_dirs(), set())

    def test_live_copy_cut_archives_fail_without_changing_db_result(self) -> None:
        self.make_db_for_live_copy_tests()
        full_tar = make_live_copy_tar(self.tmp / "full-lc.tar.gz")
        full_bytes = full_tar.read_bytes()
        cut_bytes = full_bytes[: len(full_bytes) // 2]
        full_sha = sha256_file(full_tar)[:12]
        cut_sha = hashlib.sha256(cut_bytes).hexdigest()[:12]

        with self.subTest(case="short_transfer_size_mismatch"):
            self.make_live_copy(raw_plain=full_bytes)
            self.assert_db_ok_live_failed(self.run_drill({"FAKE_RCLONE_CUT_LIVE": "1"}), "live_copy_unreadable", "size_mismatch")

        with self.subTest(case="truncated_gpg_matching_record"):
            for p in self.live_dir.iterdir():
                p.unlink()
            name = self.make_live_copy(raw_plain=full_bytes)
            enc = self.live_dir / name
            enc.write_bytes(enc.read_bytes()[: len(enc.read_bytes()) // 2])
            self.assert_db_ok_live_failed(self.run_drill(), "live_copy_unreadable", "decrypt_failed")

        with self.subTest(case="cut_tar_with_original_sha"):
            for p in self.live_dir.iterdir():
                p.unlink()
            self.make_live_copy(raw_plain=cut_bytes, sha_override=full_sha)
            self.assert_db_ok_live_failed(self.run_drill(), "live_copy_unreadable", "sha_mismatch")

        with self.subTest(case="cut_tar_with_cut_sha"):
            for p in self.live_dir.iterdir():
                p.unlink()
            self.make_live_copy(raw_plain=cut_bytes, sha_override=cut_sha)
            self.assert_db_ok_live_failed(self.run_drill(), "live_copy_unreadable", "bad_archive")

    def test_live_copy_missing_required_members(self) -> None:
        self.make_db_for_live_copy_tests()
        base = {
            "RESTORE.txt": b"restore\n",
            "archive-state/log.jsonl": b"{}\n",
            "host-state/etc/gitconfig": b"[core]\n",
            "work/ws-secret/LEAK_PATH.txt": b"LEAK_BODY_SENTINEL\n",
        }
        cases = (
            ("no_host_state", {k: v for k, v in base.items() if not k.startswith("host-state/")}),
            ("only_absent_txt", {**{k: v for k, v in base.items() if not k.startswith("host-state/")}, "host-state/ABSENT.txt": b"host-state unreadable\n"}),
            ("no_restore_txt", {k: v for k, v in base.items() if k != "RESTORE.txt"}),
            ("no_archive_log", {k: v for k, v in base.items() if k != "archive-state/log.jsonl"}),
        )
        for label, members in cases:
            with self.subTest(case=label):
                for p in self.live_dir.iterdir():
                    p.unlink()
                self.make_live_copy(members=members)
                self.assert_db_ok_live_failed(self.run_drill(), "live_copy_unreadable", "missing_required")

    def test_live_copy_old_archive_fails_with_live_copy_old(self) -> None:
        self.make_db_for_live_copy_tests()
        self.make_live_copy(hours_ago=26.5)
        lc = self.assert_db_ok_live_failed(self.run_drill(), "live_copy_old", "too_old")
        self.assertGreater(lc["age_hours"], 26.0)
        self.assertNotIn("vps-live-copy-enc/", self.calls_log.read_text(encoding="utf-8"))

    def test_live_copy_none_fails_with_live_copy_unreadable(self) -> None:
        self.make_db_for_live_copy_tests()
        with self.subTest(case="empty_dir"):
            self.assert_db_ok_live_failed(self.run_drill(), "live_copy_unreadable", "no_live_copy")
        with self.subTest(case="absent_dir"):
            shutil.rmtree(self.live_dir)
            self.assert_db_ok_live_failed(self.run_drill(), "live_copy_unreadable", "list_failed")


class TestDiskSeries(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="test-disk-series-"))

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def test_appends_jsonl_with_fs_and_top_five_dirs(self) -> None:
        roots = []
        # Create 3 roots holding 7 subdirectories of distinct sizes, plus 1 absent root.
        sizes = {
            ("r1", "alpha"): 4096 * 12,
            ("r1", "beta"): 4096 * 3,
            ("r2", "gamma"): 4096 * 20,
            ("r2", "delta"): 4096 * 8,
            ("r2", "epsilon"): 4096 * 1,
            ("r3", "zeta"): 4096 * 15,
            ("r3", "eta"): 4096 * 6,
        }
        for rname in ("r1", "r2", "r3"):
            rdir = self.tmp / rname
            rdir.mkdir()
            roots.append(str(rdir))
        for (rname, sub), nbytes in sizes.items():
            sub_dir = self.tmp / rname / sub
            sub_dir.mkdir(parents=True)
            (sub_dir / "blob.bin").write_bytes(b"x" * nbytes)
        absent_root = str(self.tmp / "does-not-exist")
        roots.append(absent_root)

        out_path = self.tmp / "measure" / "disk.jsonl"
        cmd = [
            sys.executable,
            "-I",
            "-B",
            str(DISK_SCRIPT),
            "--output",
            str(out_path),
            "--fs",
            str(self.tmp),
            "--top",
            "5",
            "--timeout",
            "30",
        ]
        for r in roots:
            cmd += ["--root", r]

        p1 = subprocess.run(cmd, capture_output=True, text=True, check=False)
        self.assertEqual(p1.returncode, 0, msg=f"out={p1.stdout} err={p1.stderr}")
        self.assertTrue(out_path.is_file())
        self.assertEqual(stat.S_IMODE(out_path.stat().st_mode), 0o644)

        lines = out_path.read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines), 1)
        rec = json.loads(lines[0])
        self.assertRegex(rec["at"], r"^\d{4}-\d{2}-\d{2}T\d{2}:\d{2}:\d{2}Z$")
        self.assertEqual(rec["fs"]["mount"], str(self.tmp))
        self.assertGreater(rec["fs"]["size_bytes"], 0)
        self.assertGreaterEqual(rec["fs"]["used_bytes"], 0)
        self.assertGreaterEqual(rec["fs"]["free_bytes"], 0)
        self.assertEqual(rec["measurement_failed"], [])
        self.assertEqual(rec["roots"][absent_root], {"status": "absent", "bytes": 0, "top_dirs": []})
        self.assertEqual(len(rec["top_dirs"]), 5)

        # Verify descending byte order and that the 5 largest subdirectories won globally.
        top_bytes = [d["bytes"] for d in rec["top_dirs"]]
        self.assertEqual(top_bytes, sorted(top_bytes, reverse=True))
        top_names = [Path(d["path"]).name for d in rec["top_dirs"]]
        self.assertEqual(top_names, ["gamma", "zeta", "alpha", "delta", "eta"])

        # Verify per-root top_dirs include subdirectories that did not make the global top-5.
        self.assertEqual(
            [Path(d["path"]).name for d in rec["roots"][str(self.tmp / "r1")]["top_dirs"]],
            ["alpha", "beta"],
        )
        self.assertEqual(
            [Path(d["path"]).name for d in rec["roots"][str(self.tmp / "r2")]["top_dirs"]],
            ["gamma", "delta", "epsilon"],
        )
        self.assertEqual(
            [Path(d["path"]).name for d in rec["roots"][str(self.tmp / "r3")]["top_dirs"]],
            ["zeta", "eta"],
        )

        # Second run appends a second line without altering the first.
        p2 = subprocess.run(cmd, capture_output=True, text=True, check=False)
        self.assertEqual(p2.returncode, 0)
        lines2 = out_path.read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(lines2), 2)
        self.assertEqual(lines2[0], lines[0])

    def test_per_root_top_five_preserves_smaller_roots_and_truncates_per_root(self) -> None:
        big_root = self.tmp / "big_root"
        small_root = self.tmp / "small_root"
        big_root.mkdir()
        small_root.mkdir()
        for idx in range(1, 8):
            sub = big_root / f"b{idx}"
            sub.mkdir()
            (sub / "blob.bin").write_bytes(b"x" * (4096 * idx * 10))
        for idx in range(1, 4):
            sub = small_root / f"s{idx}"
            sub.mkdir()
            (sub / "blob.bin").write_bytes(b"y" * (4096 * idx))

        out_path = self.tmp / "disk-per-root.jsonl"
        proc = subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                str(DISK_SCRIPT),
                "--output",
                str(out_path),
                "--fs",
                str(self.tmp),
                "--root",
                str(big_root),
                "--root",
                str(small_root),
                "--top",
                "5",
            ],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        rec = json.loads(out_path.read_text(encoding="utf-8").strip())
        self.assertEqual([Path(d["path"]).name for d in rec["top_dirs"]], ["b7", "b6", "b5", "b4", "b3"])
        self.assertEqual(
            [Path(d["path"]).name for d in rec["roots"][str(big_root)]["top_dirs"]],
            ["b7", "b6", "b5", "b4", "b3"],
        )
        self.assertEqual(
            [Path(d["path"]).name for d in rec["roots"][str(small_root)]["top_dirs"]],
            ["s3", "s2", "s1"],
        )

    def test_du_invokes_bounded_nice_ionice_timeout_and_du_x(self) -> None:
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        log_path = self.tmp / "cmd.log"
        target_root = self.tmp / "root_a"
        (target_root / "sub1").mkdir(parents=True)

        # Wrapper scripts for nice, ionice, timeout, du, df that log invocation and pass through.
        for tool in ("nice", "ionice", "timeout"):
            real = shutil.which(tool)
            if not real:
                continue
            write_exec(
                fake_bin / tool,
                f"""#!/usr/bin/env bash
echo "{tool} $*" >> "$TEST_CMD_LOG"
exec "{real}" "$@"
""",
            )
        real_du = shutil.which("du")
        write_exec(
            fake_bin / "du",
            f"""#!/usr/bin/env bash
echo "du $*" >> "$TEST_CMD_LOG"
exec "{real_du}" "$@"
""",
        )

        env = dict(os.environ)
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["TEST_CMD_LOG"] = str(log_path)
        out_path = self.tmp / "disk.jsonl"
        proc = subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                str(DISK_SCRIPT),
                "--output",
                str(out_path),
                "--fs",
                str(self.tmp),
                "--root",
                str(target_root),
                "--timeout",
                "12",
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        logged = log_path.read_text(encoding="utf-8")
        self.assertIn("nice -n 19", logged)
        self.assertIn("ionice -c 3", logged)
        self.assertIn("timeout 12", logged)
        self.assertIn("du -x -B1 --max-depth=1", logged)

    def test_du_timeout_records_measurement_failure_and_exits_1(self) -> None:
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        target_root = self.tmp / "slow_root"
        target_root.mkdir()
        # Fake timeout returns 124 for du, passes through for df.
        real_timeout = shutil.which("timeout")
        write_exec(
            fake_bin / "timeout",
            f"""#!/usr/bin/env bash
for a in "$@"; do
  case "$a" in */du|du) exit 124 ;; esac
done
exec "{real_timeout}" "$@"
""",
        )
        env = dict(os.environ)
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        out_path = self.tmp / "disk.jsonl"
        proc = subprocess.run(
            [
                sys.executable,
                "-I",
                "-B",
                str(DISK_SCRIPT),
                "--output",
                str(out_path),
                "--fs",
                str(self.tmp),
                "--root",
                str(target_root),
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 1)
        rec = json.loads(out_path.read_text(encoding="utf-8").strip())
        self.assertEqual(rec["roots"][str(target_root)], {"status": "timeout", "bytes": None, "top_dirs": []})
        self.assertEqual(rec["measurement_failed"], [{"target": str(target_root), "cause": "timeout"}])

    def _run_disk(self, extra: list[str], env: dict | None = None) -> subprocess.CompletedProcess:
        return subprocess.run(
            [sys.executable, "-I", "-B", str(DISK_SCRIPT), "--fs", str(self.tmp), *extra],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )

    def test_default_roots_hold_tmp_and_no_root_inside_another(self) -> None:
        loader = importlib.machinery.SourceFileLoader("ap_disk_series_under_test", str(DISK_SCRIPT))
        spec = importlib.util.spec_from_loader(loader.name, loader)
        module = importlib.util.module_from_spec(spec)
        loader.exec_module(module)
        roots = list(module.DEFAULT_ROOTS)
        self.assertEqual(
            set(roots),
            {
                "/root/workspace",
                "/root/.claude",
                "/var/lib/agent-platform",
                "/var/lib/ontology-platform",
                "/tmp",
                "/root/.cache",
                "/root/.local",
                "/root/.agy-accounts",
                "/root/.bun",
                "/opt",
                "/var/log",
                "/var/cache",
            },
        )
        self.assertEqual(len(roots), len(set(roots)))
        self.assertNotIn("/tmp/claude-0", roots)
        for outer in roots:
            for inner in roots:
                if outer != inner:
                    self.assertFalse(
                        inner.startswith(outer.rstrip("/") + "/"),
                        msg=f"{inner} lies inside {outer}",
                    )
        self.assertEqual(module.DEFAULT_DU_TIMEOUT, 900)
        self.assertEqual(module.DEFAULT_TOTAL_TIMEOUT, 3000)
        svc = (DEPLOY_DIR / "ap-disk-series.service").read_text(encoding="utf-8")
        start = int(re.search(r"(?m)^TimeoutStartSec=(\d+)$", svc).group(1))
        self.assertGreater(start, module.DEFAULT_TOTAL_TIMEOUT + module.DEFAULT_DF_TIMEOUT)

    def test_total_timeout_bounds_each_root_and_still_writes_the_line(self) -> None:
        fake_bin = self.tmp / "bin"
        fake_bin.mkdir()
        log_path = self.tmp / "cmd.log"
        roots = []
        for name in ("a", "b"):
            (self.tmp / name).mkdir()
            roots.append(str(self.tmp / name))
        absent_root = str(self.tmp / "gone")
        real_timeout = shutil.which("timeout")
        write_exec(
            fake_bin / "timeout",
            f"""#!/usr/bin/env bash
echo "timeout $1" >> "$TEST_CMD_LOG"
exec "{real_timeout}" "$@"
""",
        )
        # A du that runs longer than the total, so the first root ends by its bound.
        write_exec(
            fake_bin / "du",
            f"""#!/usr/bin/env bash
echo "du $*" >> "$TEST_CMD_LOG"
exec sleep 5
""",
        )
        env = dict(os.environ)
        env["PATH"] = f"{fake_bin}:{env.get('PATH', '')}"
        env["TEST_CMD_LOG"] = str(log_path)
        out_path = self.tmp / "disk.jsonl"
        proc = self._run_disk(
            [
                "--output", str(out_path),
                "--timeout", "900",
                "--total-timeout", "2",
                "--root", roots[0],
                "--root", roots[1],
                "--root", absent_root,
            ],
            env=env,
        )
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        rec = json.loads(out_path.read_text(encoding="utf-8").strip())
        self.assertEqual(set(rec), {"at", "fs", "top_dirs", "roots", "measurement_failed"})
        self.assertEqual(rec["roots"][roots[0]], {"status": "timeout", "bytes": None, "top_dirs": []})
        self.assertEqual(rec["roots"][roots[1]], {"status": "timeout", "bytes": None, "top_dirs": []})
        self.assertEqual(rec["roots"][absent_root], {"status": "absent", "bytes": 0, "top_dirs": []})
        self.assertEqual(
            rec["measurement_failed"],
            [
                {"target": roots[0], "cause": "timeout"},
                {"target": roots[1], "cause": "timeout"},
            ],
        )
        logged = log_path.read_text(encoding="utf-8").splitlines()
        # df is bounded too; the one du that ran got the whole seconds left of the total, as an integer.
        self.assertIn("timeout 1", logged)
        self.assertEqual(len([line for line in logged if line.startswith("du ")]), 1)
        self.assertFalse([line for line in logged if re.search(r"\d\.\d", line)])

    def test_total_timeout_must_be_at_least_one(self) -> None:
        proc = self._run_disk(["--stdout-only", "--total-timeout", "0", "--root", str(self.tmp)])
        self.assertEqual(proc.returncode, 2)

    def test_an_absent_root_is_no_failure(self) -> None:
        present = self.tmp / "present"
        present.mkdir()
        (present / "blob.bin").write_bytes(b"x" * 4096)
        absent_root = str(self.tmp / "gone")
        out_path = self.tmp / "disk.jsonl"
        proc = self._run_disk(
            ["--output", str(out_path), "--root", absent_root, "--root", str(present)]
        )
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        rec = json.loads(out_path.read_text(encoding="utf-8").strip())
        self.assertEqual(rec["roots"][absent_root], {"status": "absent", "bytes": 0, "top_dirs": []})
        self.assertEqual(rec["roots"][str(present)]["status"], "ok")
        self.assertEqual(rec["measurement_failed"], [])


class TestDeployUnitsAndDocs(unittest.TestCase):
    def test_restore_drill_units_contract(self) -> None:
        svc = (DEPLOY_DIR / "ap-restore-drill.service").read_text(encoding="utf-8")
        tmr = (DEPLOY_DIR / "ap-restore-drill.timer").read_text(encoding="utf-8")
        script = DRILL_SCRIPT.read_text(encoding="utf-8")
        self.assertIn("ExecStart=/bin/bash /root/workspace/platforms/lifecycle-platform/scripts/restore-drill.sh", svc)
        self.assertIn("ExecStopPost=/bin/sh -c 'rm -rf /dev/shm/ap-restore-drill.*'", svc)
        self.assertIn("Environment=ONT_ROLE=measure", svc)
        self.assertIn("TimeoutStartSec=1800", svc)
        self.assertIn("UMask=0077", svc)
        self.assertNotIn("SuccessExitStatus=", svc)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("RandomizedDelaySec=10m", tmr)
        self.assertIn("OnCalendar=*-*-01 20:00:00 UTC", tmr)
        self.assertIn("shm_base=${AP_DRILL_SHM_BASE-/dev/shm}", script)

    def test_each_drill_has_a_unit_of_its_own_so_that_neither_hides_the_other(self) -> None:
        run = "ExecStart=/bin/bash /root/workspace/platforms/lifecycle-platform/scripts/restore-drill.sh"
        settings = "/etc/agent-platform/backup-academy.json"
        work, own = (
            (DEPLOY_DIR / f"{name}.service").read_text(encoding="utf-8").splitlines()
            for name in ("ap-restore-drill", "ap-restore-drill-academy")
        )
        for lines in (work, own):
            self.assertEqual([l for l in lines if l.startswith("Exec") and "StopPost" not in l], [run])
        self.assertFalse([l for l in work if "academy" in l.lower()])
        # Without its settings the drill of the Academy is skipped and does not fail; a drill that ran and failed does.
        self.assertIn(f"ConditionPathExists={settings}", own[: own.index("[Service]")])
        self.assertFalse([l for l in own if l.startswith("SuccessExitStatus=")])
        for line in (
            f"Environment=AP_BACKUP_CONFIG={settings}",
            "Environment=AP_DRILL_DOMAIN=academy_memory",
            "Environment=AP_DRILL_RECORD_STORE=/var/lib/ontology-platform/ont/v2",
            "UMask=0077",
        ):
            self.assertIn(line, own)
        self.assertIn("TimeoutStartSec=900", "\n".join(own))
        # The drill of the work sweeps /dev/shm/ap-restore-drill.* of the host, at its start and at its end.
        self.assertTrue([l for l in own if l.startswith("TemporaryFileSystem=/dev/shm:")])
        self.assertFalse([l for l in own if l.startswith("ExecStopPost=")])
        tmr = (DEPLOY_DIR / "ap-restore-drill-academy.timer").read_text(encoding="utf-8")
        self.assertIn("OnCalendar=*-*-01 21:00:00 UTC", tmr)
        self.assertIn("RandomizedDelaySec=10m", tmr)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("WantedBy=timers.target", tmr)

    def test_ont_backup_services_have_timeout_and_keep_installed_path(self) -> None:
        for name in ("ont-backup.service", "ont-backup-academy.service"):
            svc = (DEPLOY_DIR / name).read_text(encoding="utf-8")
            self.assertIn("TimeoutStartSec=1800", svc, name)
            self.assertIn("ExecStart=/usr/local/lib/agent-platform/backup-store.sh", svc, name)

    def test_the_readme_names_the_directory_and_the_files_of_each_drill(self) -> None:
        text = DEPLOY_README.read_text(encoding="utf-8")
        section = text.split("## Monthly restore drill", 1)[1].split("\n## ", 1)[0]
        for name in ("`ap-pg-hot-*.dump`", "`${AP_PG_DIR:-/var/lib/agent-platform/pg}/dumps/`", "`ap-pg-academy-*.dump`",
                     "`${AP_PG_DIR:-/var/lib/agent-platform/pg}/dumps-academy/`", "ap-restore-drill-academy.service"):
            self.assertIn(name, section)

    def test_disk_series_units_contract(self) -> None:
        svc = (DEPLOY_DIR / "ap-disk-series.service").read_text(encoding="utf-8")
        tmr = (DEPLOY_DIR / "ap-disk-series.timer").read_text(encoding="utf-8")
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-disk-series --output /var/lib/agent-platform/measure/disk.jsonl",
            svc,
        )
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        self.assertIn("TimeoutStartSec=3600", svc)
        self.assertIn("Slice=night.slice", svc)
        self.assertNotIn("CPUQuota=", svc)
        self.assertIn("Persistent=true", tmr)
        self.assertIn("OnCalendar=*-*-* 15:05:10 UTC", tmr)

    def test_deploy_readme_documents_backup_key_and_units(self) -> None:
        text = DEPLOY_README.read_text(encoding="utf-8")
        self.assertIn(SECRET_NAME, text)
        self.assertIn(PROJECT_ID, text)
        self.assertIn("/etc/agent-platform/backup-recipient.asc", text)
        self.assertIn(KEY_FINGERPRINT, text)
        self.assertIn("ap-restore-drill.service", text)
        self.assertIn("ap-restore-drill.timer", text)
        self.assertIn("ap-disk-series.service", text)
        self.assertIn("ap-disk-series.timer", text)
        self.assertIn("/var/lib/agent-platform/measure/disk.jsonl", text)
        self.assertIn("authorized Lead restores only", text)
        self.assertIn("content/runtime-references/ONTOLOGY-USE.md", text)
        self.assertIn("pg-hot-*.dump.gpg", text)
        # The hot restore is cited by its section, and the section holds it: line numbers moved unseen.
        named = re.search(
            r'hot restore procedure of `docs/runbooks/ap-pg\.md` \(section "([^"]+)"', text
        )
        self.assertIsNotNone(named, "deploy/README.md names no section for the hot restore")
        runbook = (REPO_ROOT / "docs/runbooks/ap-pg.md").read_text(encoding="utf-8")
        sections = [
            part for part in re.split(r"(?m)^## ", runbook)[1:] if part.startswith(named.group(1))
        ]
        self.assertEqual(len(sections), 1, named.group(1))
        self.assertIn("Hot restore procedure", sections[0])
        self.assertRegex(sections[0], r"(?m)^3\. For a full disaster recovery")


class TestRestoreDrillPg(unittest.TestCase):
    """Offline tests for scripts/restore-drill.sh on PostgreSQL-backed stores."""

    @classmethod
    def setUpClass(cls) -> None:
        cls.gpg_bin = shutil.which("gpg")
        if not cls.gpg_bin:
            raise unittest.SkipTest("gpg not available on PATH")
        cls.gpg_home = Path(tempfile.mkdtemp(prefix="drlpg.", dir="/tmp"))
        os.chmod(cls.gpg_home, 0o700)
        gpg_env = clean_gpg_env()
        gpg_env["GNUPGHOME"] = str(cls.gpg_home)
        base_cmd = [
            cls.gpg_bin,
            "--homedir",
            str(cls.gpg_home),
            "--batch",
            "--no-tty",
            "--pinentry-mode",
            "loopback",
            "--passphrase",
            "",
        ]
        gen = subprocess.run(
            base_cmd + ["--quick-generate-key", "drill-pg@example.invalid", "default", "default", "never"],
            env=gpg_env,
            capture_output=True,
            text=True,
            check=False,
        )
        if gen.returncode != 0:
            raise RuntimeError(f"failed to generate throwaway gpg key: {gen.stderr}")
        pub = subprocess.run(base_cmd + ["--armor", "--export"], env=gpg_env, capture_output=True, check=True)
        sec = subprocess.run(
            base_cmd + ["--armor", "--export-secret-keys"], env=gpg_env, capture_output=True, check=True
        )
        cls.pub_asc = cls.gpg_home / "recipient.asc"
        cls.sec_asc = cls.gpg_home / "secret.asc"
        cls.pub_asc.write_bytes(pub.stdout)
        cls.sec_asc.write_bytes(sec.stdout)
        os.chmod(cls.sec_asc, 0o600)
        subprocess.run(
            ["gpgconf", "--homedir", str(cls.gpg_home), "--kill", "all"],
            env=gpg_env,
            capture_output=True,
            check=False,
        )

    @classmethod
    def tearDownClass(cls) -> None:
        if getattr(cls, "gpg_home", None) and cls.gpg_home.exists():
            subprocess.run(
                ["gpgconf", "--homedir", str(cls.gpg_home), "--kill", "all"],
                capture_output=True,
                check=False,
            )
            shutil.rmtree(cls.gpg_home, ignore_errors=True)

    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="test-restore-drill-pg-"))
        self.shm_base = Path(tempfile.mkdtemp(prefix="drlps.", dir="/dev/shm"))
        os.chmod(self.shm_base, 0o700)
        self.fake_bin = self.tmp / "bin"
        self.fake_bin.mkdir()
        self.remote_dir = self.tmp / "remote" / "r" / "enc"
        self.remote_dir.mkdir(parents=True)
        self.live_dir = self.tmp / "remote" / "r" / "vps-live-copy-enc"
        self.live_dir.mkdir(parents=True)
        self.store_dir = self.tmp / "store"
        self.store_dir.mkdir()
        self.pg_dir = self.tmp / "pg"
        (self.pg_dir / "dumps").mkdir(parents=True)
        self.calls_log = self.tmp / "calls.log"
        self.ont_body_log = self.tmp / "ont_body.json"
        self.cfg_path = self.tmp / "backup.json"
        self.cfg_path.write_text(
            json.dumps({"store": str(self.store_dir), "remote": "r:enc"}),
            encoding="utf-8",
        )
        self.valid_marker = {
            "backend": "postgresql",
            "socket_dir": "/run/ap-pg/socket",
            "port": 5432,
            "database": "corpus",
            "user": "ont_engine",
            "domains": [
                {"name": "work", "pg_schema": "work"},
                {"name": "academy_memory", "pg_schema": "academy_memory"},
            ],
        }
        (self.store_dir / "backend.json").write_text(json.dumps(self.valid_marker), encoding="utf-8")

        write_exec(
            self.fake_bin / "rclone",
            """#!/usr/bin/env bash
set -euo pipefail
verb=$1
echo "rclone $*" >> "$TEST_CALLS_LOG"
dir() { printf '%s/remote/%s' "$TEST_TMP" "${1/:/\\/}"; }
case "$verb" in
  lsf)
    target=$(dir "$2")
    if [[ "$*" == *"--format hsp"* ]]; then
      python3 -I - "$target" <<'PY'
import hashlib, os, sys
d = sys.argv[1]
if not os.path.isdir(d):
    sys.exit(1)
for n in sorted(os.listdir(d)):
    p = os.path.join(d, n)
    if os.path.isfile(p):
        with open(p, "rb") as f:
            h = hashlib.file_digest(f, "md5").hexdigest()
        print(f"{h};{os.path.getsize(p)};{n}")
PY
    else
      ls -1 "$target"
    fi
    ;;
  copyto)
    echo "DECOY_RCLONE_SECRET" >&2
    cp "$(dir "${2%/*}")/${2##*/}" "$3"
    ;;
  *) exit 9 ;;
esac
""",
        )
        write_exec(
            self.fake_bin / "gcloud",
            """#!/usr/bin/env bash
set -euo pipefail
echo "gcloud $*" >> "$TEST_CALLS_LOG"
cat "$TEST_SECRET_KEY_FILE"
""",
        )
        write_exec(
            self.fake_bin / "ap-pg",
            """#!/usr/bin/env bash
set -euo pipefail
echo "ap-pg $*" >> "$TEST_CALLS_LOG"
case "$1" in
  scratch-create)
    [[ "$2" =~ ^rehearse_[a-z0-9_]{1,54}$ ]] || exit 2
    if [ -n "${FAKE_SCRATCH_BAD_JSON:-}" ]; then
      echo "not json"
      exit 0
    fi
    printf '{"ok":true,"verb":"scratch-create","database":"%s","owner":"ont_engine"}\\n' "$2"
    ;;
  scratch-drop)
    [[ "$2" =~ ^rehearse_[a-z0-9_]{1,54}$ ]] || exit 2
    printf '{"ok":true,"verb":"scratch-drop","database":"%s"}\\n' "$2"
    ;;
  restore)
    [ "$2 $4 $6" = "--file --database --into" ] && [ -s "$3" ] && [[ "$7" =~ ^rehearse_drill_(academy_)?[a-z0-9]+$ ]] || exit 2
    if [ -n "${FAKE_RESTORE_BAD_JSON:-}" ]; then
      echo "not json"
      exit 0
    fi
    if [ -n "${FAKE_RESTORE_FAIL:-}" ] || [ -n "${FAKE_PG_RESTORE_FAIL:-}" ]; then
      echo '{"ok":false,"verb":"restore","error":"pg_restore_failed"}'
      exit 1
    fi
    if [ -n "${FAKE_RESTORE_HANGS:-}" ]; then
      echo $$ > "$FAKE_RESTORE_HANGS"
      exec sleep 60
    fi
    printf '{"ok":true,"verb":"restore","database":"%s","into":"%s","relations":6}\\n' "$5" "$7"
    ;;
  *) exit 9 ;;
esac
""",
        )
        write_exec(
            self.fake_bin / "docker",
            """#!/usr/bin/env bash
set -euo pipefail
echo "docker $*" >> "$TEST_CALLS_LOG"
for arg in "$@"; do
  if [ "$arg" = "pg_restore" ]; then
    cat > /dev/null
    [ -z "${FAKE_PG_RESTORE_FAIL:-}" ] || { echo "pg_restore: failed" >&2; exit 1; }
    exit 0
  fi
  if [ "$arg" = "psql" ]; then
    sql=$(cat)
    if [[ "$sql" == *"FROM pg_database"* ]]; then
      [ -z "${FAKE_STALE_DBS:-}" ] || printf '%s\\n' $FAKE_STALE_DBS
      exit 0
    fi
    python3 -I - "$sql" <<'PY'
import json, os, sys

sql = sys.argv[1]
raw = os.environ.get("FAKE_RESTORED_TABLES_JSON", "")
if raw:
    tables = json.loads(raw)
else:
    tables = [
        ["work", "heads", 3],
        ["work", "history", 5],
        ["work", "action_log", 4],
        ["academy_memory", "heads", 2],
        ["academy_memory", "history", 1],
        ["academy_memory", "action_log", 0],
    ]
if "json_agg(json_build_array(n.nspname" in sql:
    out = []
    for s, t, _n in tables:
        if s in ("pg_catalog", "information_schema", "pg_toast"):
            continue
        if "NOT IN" in sql and "'" + s.replace("'", "''") + "'" in sql:
            continue
        out.append([s, t])
    print(json.dumps(out))
elif "json_agg(json_build_array(" in sql:
    out = []
    for s, t, n in tables:
        lit_s = "'" + s.replace("'", "''") + "'"
        lit_t = "'" + t.replace("'", "''") + "'"
        if lit_s in sql and lit_t in sql:
            out.append([s, t, n])
    print(json.dumps(out))
else:
    for s, t, n in tables:
        if t in ("heads", "history", "action_log"):
            print(f"{s}\\t{t}\\t{n}")
PY
    exit 0
  fi
done
exit 9
""",
        )
        write_exec(
            self.fake_bin / "ont",
            """#!/usr/bin/env bash
set -euo pipefail
echo "ont $*" >> "$TEST_CALLS_LOG"
cat > "$TEST_ONT_BODY_LOG"
echo '{"status":"ok","result":{"outcome":"applied"}}'
""",
        )

    def tearDown(self) -> None:
        shutil.rmtree(self.shm_base, ignore_errors=True)
        shutil.rmtree(self.tmp, ignore_errors=True)

    def make_pg_tar(
        self,
        name: str = "ap-pg-hot-20261219T010000Z.dump",
        member: str = "corpus.dump",
        data: bytes = b"PGDMP-DATA",
        counts: dict[str, int] | None = None,
        counts_bytes: bytes | None = None,
        include_counts: bool = True,
    ) -> Path:
        import io
        import tarfile

        src = self.tmp / member
        src.write_bytes(data)
        dbname = member.removesuffix(".dump")
        tar_path = self.tmp / name
        with tarfile.open(tar_path, "w") as tf:
            tf.add(src, arcname=member)
            if include_counts:
                if counts_bytes is None:
                    tbl = counts if counts is not None else {
                        '"work"."heads"': 3,
                        '"work"."history"': 5,
                        '"work"."action_log"': 4,
                        '"academy_memory"."heads"': 2,
                        '"academy_memory"."history"': 1,
                        '"academy_memory"."action_log"': 0,
                    }
                    counts_bytes = json.dumps(
                        {"schema": 1, "database": dbname, "tables": tbl},
                        sort_keys=True,
                        separators=(",", ":"),
                    ).encode("utf-8") + b"\n"
                info = tarfile.TarInfo(name=f"{dbname}.counts.json")
                info.size = len(counts_bytes)
                info.mode = 0o600
                tf.addfile(info, io.BytesIO(counts_bytes))
        return tar_path

    def encrypt_to_remote(self, plain: Path, remote_name: str) -> Path:
        dst = self.remote_dir / remote_name
        enc_home = self.tmp / "enc-gnupg"
        enc_home.mkdir(mode=0o700, exist_ok=True)
        os.chmod(enc_home, 0o700)
        env = clean_gpg_env()
        env["GNUPGHOME"] = str(enc_home)
        proc = subprocess.run(
            [
                self.gpg_bin,
                "--batch",
                "--no-tty",
                "--no-autostart",
                "--quiet",
                "--ignore-time-conflict",
                "--ignore-valid-from",
                "--encrypt",
                "--recipient-file",
                str(self.pub_asc),
                "--output",
                str(dst),
                "--",
                str(plain),
            ],
            env=env,
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(proc.returncode, 0, msg=proc.stderr)
        return dst

    def run_drill(self, extra_env: dict[str, str] | None = None) -> subprocess.CompletedProcess:
        env = clean_gpg_env()
        env["PATH"] = f"{self.fake_bin}:{env.get('PATH', '')}"
        env["AP_BACKUP_CONFIG"] = str(self.cfg_path)
        env["AP_DRILL_SHM_BASE"] = str(self.shm_base)
        env["AP_PG_DIR"] = str(self.pg_dir)
        env["AP_PG_BIN"] = str(self.fake_bin / "ap-pg")
        env["ONT_ROLE"] = "measure"
        env["TEST_TMP"] = str(self.tmp)
        env["TEST_CALLS_LOG"] = str(self.calls_log)
        env["TEST_SECRET_KEY_FILE"] = str(self.sec_asc)
        env["TEST_ONT_BODY_LOG"] = str(self.ont_body_log)
        if extra_env:
            env.update(extra_env)
        return subprocess.run(
            ["bash", str(DRILL_SCRIPT)],
            env=env,
            capture_output=True,
            text=True,
            timeout=120,
            check=False,
        )

    def test_pg_happy_path_with_matching_local_dump_and_scratch_cleanup(self) -> None:
        stamp = fresh_stamp(hours_ago=1)
        tar_path = self.make_pg_tar(name=f"ap-pg-hot-{stamp}.dump")
        sha = sha256_file(tar_path)
        remote_name = f"pg-hot-{stamp}-{sha[:12]}.dump.gpg"
        self.encrypt_to_remote(tar_path, remote_name)
        shutil.copy2(tar_path, self.pg_dir / "dumps" / f"ap-pg-hot-{stamp}.dump")
        lc = make_live_copy_tar(self.tmp / "pg-lc.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{stamp}-{sha256_file(lc)[:12]}.tar.gz.gpg")

        proc = self.run_drill()
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        self.assertEqual(list(self.shm_base.glob("ap-restore-drill.*")), [])
        self.assertNotIn("DECOY_RCLONE_SECRET", proc.stdout + proc.stderr)
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "ok")
        self.assertIsNone(summary["code"])
        self.assertEqual(summary["remote_file"], remote_name)
        self.assertEqual(summary["sha256_prefix"], sha[:12])
        self.assertEqual(summary["integrity"], "ok")
        self.assertEqual(
            summary["counts"],
            {
                "work": {"heads": 3, "history": 5, "action_log": 4},
                "academy_memory": {"heads": 2, "history": 1, "action_log": 0},
            },
        )
        self.assertEqual(summary["local_backup"], f"ap-pg-hot-{stamp}.dump")
        self.assertTrue(summary["local_sha_match"])
        self.assertEqual(
            summary["local_counts"],
            {
                "work": {"heads": 3, "history": 5, "action_log": 4},
                "academy_memory": {"heads": 2, "history": 1, "action_log": 0},
            },
        )
        self.assertEqual(summary["count_differences"], [])
        self.assertEqual(summary["count_differences_total"], 0)
        self.assertTrue(summary["eval_run_recorded"])

        ont_body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(ont_body["parameters"]["suite"], "backup-restore-drill")
        self.assertEqual(ont_body["parameters"]["target_model"], "work-postgresql")
        self.assertEqual(ont_body["parameters"]["effort"], "deterministic")
        self.assertEqual(ont_body["parameters"]["score_bps"], 10000)

        calls = self.calls_log.read_text(encoding="utf-8").splitlines()
        self.assertFalse(any("scratch-create" in c for c in calls), "hot restore must go through ap-pg restore")
        restore_calls = [c for c in calls if c.startswith("ap-pg restore ")]
        drop_calls = [c for c in calls if c.startswith("ap-pg scratch-drop ")]
        self.assertEqual(len(restore_calls), 1)
        self.assertEqual(len(drop_calls), 1)
        scratch_db = restore_calls[0].split()[-1]
        self.assertRegex(scratch_db, r"^rehearse_drill_[0-9]{8}t[0-9]{6}z$")
        self.assertEqual(drop_calls[0].split()[-1], scratch_db)
        self.assertIn("--database corpus --into " + scratch_db, restore_calls[0])

    def private_remote(self) -> tuple[str, str]:
        """The Academy's marker, its newest dump on the remote and in its own directory, and a hot dump of the work."""
        marker = {**self.valid_marker, "database": "academy", "user": "academy_engine",
                  "domains": [{"name": "academy_memory", "pg_schema": "academy_memory"}]}
        (self.store_dir / "backend.json").write_text(json.dumps(marker), encoding="utf-8")
        own_stamp = fresh_stamp(hours_ago=2)
        hot_stamp = fresh_stamp(hours_ago=1)
        own = self.make_pg_tar(name=f"ap-pg-academy-{own_stamp}.dump", member="academy.dump", data=b"PGDMP-OWN")
        (self.pg_dir / "dumps-academy").mkdir()
        shutil.copy2(own, self.pg_dir / "dumps-academy")
        name = f"pg-academy-{own_stamp}-{sha256_file(own)[:12]}.dump.gpg"
        self.encrypt_to_remote(own, name)
        hot = self.make_pg_tar(name=f"ap-pg-hot-{hot_stamp}.dump", data=b"PGDMP-OTHER")
        shutil.copy2(hot, self.pg_dir / "dumps")
        self.encrypt_to_remote(hot, f"pg-hot-{hot_stamp}-{sha256_file(hot)[:12]}.dump.gpg")
        return name, own.name

    def test_a_private_dump_is_restored_into_a_copy_closed_to_the_role_of_the_work(self) -> None:
        name, own = self.private_remote()
        proc = self.run_drill({"AP_DRILL_DOMAIN": "academy_memory", "AP_DRILL_RECORD_STORE": "/invented/work"})
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual((summary["remote_file"], summary["local_backup"], summary["local_sha_match"]), (name, own, True))
        self.assertEqual(summary["counts"], {"academy_memory": {"heads": 2, "history": 1, "action_log": 0}})
        calls = self.calls_log.read_text(encoding="utf-8").splitlines()
        self.assertFalse(any("scratch-create" in c for c in calls), "scratch-create would give the copy to ont_engine")
        restored = [c.split()[-1] for c in calls if c.startswith("ap-pg restore ")]
        self.assertEqual([c for c in calls if c.startswith("ap-pg scratch-drop ")], [f"ap-pg scratch-drop {restored[0]}"])
        self.assertTrue(any(c.startswith("ont --store /invented/work action apply") for c in calls))
        body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(body["parameters"]["target_model"], "academy_memory-postgresql")
        self.assertEqual(list(self.shm_base.glob("ap-restore-drill.*")), [])

    def test_a_private_dump_that_does_not_restore_fails_the_drill_and_leaves_nothing(self) -> None:
        self.private_remote()
        proc = self.run_drill({"FAKE_RESTORE_FAIL": "1"})
        summary = json.loads(proc.stdout.strip())
        self.assertEqual((proc.returncode, summary["code"]), (1, "pg_restore_failed"))
        self.assertIn("ap-pg scratch-drop rehearse_drill_academy_", self.calls_log.read_text(encoding="utf-8"))
        self.assertEqual(list(self.shm_base.glob("ap-restore-drill.*")), [])

    def test_each_drill_sweeps_its_own_stale_copies_and_leaves_those_of_the_other(self) -> None:
        of_work, of_academy = "rehearse_drill_20261201t000000z", "rehearse_drill_academy_20261201t000000z"
        stale = {"FAKE_STALE_DBS": f"{of_work} {of_academy}"}
        tar_path = self.make_pg_tar()
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-sweep-lc.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        for own, other in ((of_work, of_academy), (of_academy, of_work)):
            with self.subTest(own):
                self.calls_log.unlink(missing_ok=True)
                proc = self.run_drill(stale)
                self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
                calls = self.calls_log.read_text(encoding="utf-8").splitlines()
                self.assertIn(f"ap-pg scratch-drop {own}", calls)
                self.assertNotIn(f"ap-pg scratch-drop {other}", calls)
                if own == of_academy:
                    self.assertNotIn("live_copy", json.loads(proc.stdout.strip()))
            if own == of_work:
                shutil.rmtree(self.live_dir)
                self.private_remote()

    def test_a_private_store_that_went_back_to_sqlite_still_sweeps_the_copies_of_its_drill(self) -> None:
        (self.store_dir / "backend.json").unlink()
        of_work, of_academy = "rehearse_drill_20261201t000000z", "rehearse_drill_academy_20261201t000000z"
        for domain, dropped in (("academy_memory", [f"ap-pg scratch-drop {of_academy}"]), ("work", [])):
            with self.subTest(domain):
                self.calls_log.unlink(missing_ok=True)
                self.run_drill({"AP_DRILL_DOMAIN": domain, "FAKE_STALE_DBS": f"{of_work} {of_academy}"})
                calls = self.calls_log.read_text(encoding="utf-8").splitlines()
                self.assertEqual([c for c in calls if c.startswith("ap-pg ")], dropped)

    def drill_calls(self) -> list[str]:
        calls = self.calls_log.read_text(encoding="utf-8").splitlines() if self.calls_log.exists() else []
        return [c for c in calls if c.startswith("ap-pg ")]

    def test_a_drill_leaves_the_copies_of_another_one_that_still_runs(self) -> None:
        of_academy = "rehearse_drill_academy_20261201t000000z"
        academy = {"AP_DRILL_DOMAIN": "academy_memory", "FAKE_STALE_DBS": of_academy, "AP_DRILL_LOCK_WAIT": "0"}
        self.private_remote()
        with open(self.pg_dir / "restore-drill-academy.lock", "ab") as other:
            fcntl.flock(other, fcntl.LOCK_EX)
            proc = self.run_drill(academy)
            summary = json.loads(proc.stdout.strip())
            self.assertEqual((proc.returncode, summary["code"], self.drill_calls()), (1, "drill_running", []))
            # Back on SQLite the drill needs no copy: it leaves those that are there and goes on.
            marker = (self.store_dir / "backend.json").read_text(encoding="utf-8")
            (self.store_dir / "backend.json").unlink()
            proc = self.run_drill(academy)
            self.assertEqual((json.loads(proc.stdout.strip())["code"], self.drill_calls()), ("no_remote_backup", []))
            # The drill of the work has a lock of its own.
            lc = make_live_copy_tar(self.tmp / "pg-lock-lc.tar.gz")
            self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
            (self.store_dir / "backend.json").write_text(json.dumps(self.valid_marker), encoding="utf-8")
            self.assertEqual(self.run_drill({"AP_DRILL_LOCK_WAIT": "0"}).returncode, 0)
        (self.store_dir / "backend.json").write_text(marker, encoding="utf-8")
        proc = self.run_drill(academy)
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        self.assertIn(f"ap-pg scratch-drop {of_academy}", self.drill_calls())

    def test_a_drill_whose_lock_cannot_be_opened_says_so_and_drops_nothing(self) -> None:
        self.private_remote()
        (self.pg_dir / "restore-drill-academy.lock").mkdir()
        proc = self.run_drill({"FAKE_STALE_DBS": "rehearse_drill_academy_20261201t000000z"})
        self.assertEqual((proc.returncode, json.loads(proc.stdout.strip())["code"], self.drill_calls()),
                         (1, "lock_unavailable", []))

    def test_the_lock_lasts_as_long_as_the_drill_and_no_agent_of_gpg_keeps_it(self) -> None:
        self.private_remote()
        hangs = self.tmp / "hangs"
        env = {**clean_gpg_env(), "PATH": f"{self.fake_bin}:{os.environ.get('PATH', '')}", "AP_BACKUP_CONFIG": str(self.cfg_path),
               "AP_DRILL_SHM_BASE": str(self.shm_base), "AP_PG_DIR": str(self.pg_dir), "AP_PG_BIN": str(self.fake_bin / "ap-pg"),
               "TEST_TMP": str(self.tmp), "TEST_CALLS_LOG": str(self.calls_log), "TEST_SECRET_KEY_FILE": str(self.sec_asc),
               "TEST_ONT_BODY_LOG": str(self.ont_body_log), "FAKE_RESTORE_HANGS": str(hangs)}
        drill = subprocess.Popen(["bash", str(DRILL_SCRIPT)], env=env, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        try:
            deadline = time.monotonic() + 60
            while not (hangs.exists() and hangs.read_text().strip()) and time.monotonic() < deadline:
                time.sleep(0.05)
            lock = ["flock", "-n", str(self.pg_dir / "restore-drill-academy.lock"), "true"]
            self.assertNotEqual(subprocess.run(lock).returncode, 0, "the copy is being made")
            drill.kill()
            drill.wait()
            self.assertNotEqual(subprocess.run(lock).returncode, 0, "the restore that it started goes on")
            os.kill(int(hangs.read_text()), signal.SIGKILL)
            while subprocess.run(lock).returncode != 0:
                self.assertLess(time.monotonic(), deadline, "somebody else has kept the lock")
                time.sleep(0.05)
        finally:
            drill.kill()
            drill.wait()
            for home in self.shm_base.glob("ap-restore-drill.*/gnupg"):
                subprocess.run(["gpgconf", "--homedir", str(home), "--kill", "all"], capture_output=True, timeout=30)

    def test_pg_restore_failure_still_drops_scratch_db_and_cleans_shm(self) -> None:
        tar_path = self.make_pg_tar()
        sha = sha256_file(tar_path)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha[:12]}.dump.gpg")

        proc = self.run_drill({"FAKE_PG_RESTORE_FAIL": "1"})
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(list(self.shm_base.glob("ap-restore-drill.*")), [])
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "pg_restore_failed")
        self.assertTrue(summary["eval_run_recorded"])
        calls = self.calls_log.read_text(encoding="utf-8").splitlines()
        self.assertTrue(any(c.startswith("ap-pg restore ") for c in calls))
        self.assertTrue(any(c.startswith("ap-pg scratch-drop ") for c in calls))

    def test_pg_corrupt_tar_fails_without_creating_scratch_db(self) -> None:
        bad = self.tmp / "bad.dump"
        bad.write_bytes(b"not a tar archive")
        sha = sha256_file(bad)
        self.encrypt_to_remote(bad, f"pg-hot-{fresh_stamp()}-{sha[:12]}.dump.gpg")

        proc = self.run_drill()
        self.assertNotEqual(proc.returncode, 0)
        self.assertEqual(list(self.shm_base.glob("ap-restore-drill.*")), [])
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], "pg_dump_inspect_failed")
        calls = self.calls_log.read_text(encoding="utf-8") if self.calls_log.exists() else ""
        self.assertNotIn("ap-pg restore", calls)

    def test_pg_happy_path_matches_older_kept_local_dump_and_handles_none(self) -> None:
        older_stamp = fresh_stamp(hours_ago=2)
        newer_stamp = fresh_stamp(hours_ago=1)
        tar_path = self.make_pg_tar(name=f"ap-pg-hot-{older_stamp}.dump", data=b"PGDMP-MATCH")
        newer_tar = self.make_pg_tar(name=f"ap-pg-hot-{newer_stamp}.dump", data=b"PGDMP-NEWER")
        sha = sha256_file(tar_path)
        remote_name = f"pg-hot-{newer_stamp}-{sha[:12]}.dump.gpg"
        self.encrypt_to_remote(tar_path, remote_name)
        shutil.copy2(tar_path, self.pg_dir / "dumps" / f"ap-pg-hot-{older_stamp}.dump")
        shutil.copy2(newer_tar, self.pg_dir / "dumps" / f"ap-pg-hot-{newer_stamp}.dump")
        lc = make_live_copy_tar(self.tmp / "pg-lc2.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{newer_stamp}-{sha256_file(lc)[:12]}.tar.gz.gpg")

        proc = self.run_drill()
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["local_backup"], f"ap-pg-hot-{older_stamp}.dump")
        self.assertTrue(summary["local_sha_match"])

        # With no local dumps kept, local_sha_match is None (not False).
        for p in (self.pg_dir / "dumps").iterdir():
            p.unlink()
        proc_none = self.run_drill()
        self.assertEqual(proc_none.returncode, 0, msg=f"out={proc_none.stdout} err={proc_none.stderr}")
        summary_none = json.loads(proc_none.stdout.strip())
        self.assertIsNone(summary_none["local_backup"])
        self.assertIsNone(summary_none["local_sha_match"])

    def test_pg_sweeps_stale_scratch_dbs_and_drops_on_bad_restore_json(self) -> None:
        tar_path = self.make_pg_tar()
        sha = sha256_file(tar_path)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha[:12]}.dump.gpg")

        proc = self.run_drill(
            {
                "FAKE_STALE_DBS": "rehearse_drill_20261201t000000z",
                "FAKE_RESTORE_BAD_JSON": "1",
            }
        )
        self.assertNotEqual(proc.returncode, 0)
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["code"], "pg_restore_failed")
        calls = self.calls_log.read_text(encoding="utf-8").splitlines()
        self.assertIn("ap-pg scratch-drop rehearse_drill_20261201t000000z", calls)
        restore_calls = [c for c in calls if c.startswith("ap-pg restore ")]
        self.assertEqual(len(restore_calls), 1)
        new_db = restore_calls[0].split()[-1]
        self.assertIn(f"ap-pg scratch-drop {new_db}", calls)

    def test_pg_remote_backup_older_than_26_hours_fails_without_restore(self) -> None:
        tar_path = self.make_pg_tar()
        sha = sha256_file(tar_path)
        old_name = f"pg-hot-{fresh_stamp(hours_ago=27)}-{sha[:12]}.dump.gpg"
        self.encrypt_to_remote(tar_path, old_name)
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["code"], "remote_backup_old")
        self.assertEqual(summary["remote_file"], old_name)
        calls = self.calls_log.read_text(encoding="utf-8")
        self.assertNotIn("ap-pg restore", calls)
        self.assertNotIn("rclone copyto", calls)

    def test_pg_remote_backup_in_future_more_than_1_hour_fails_without_restore(self) -> None:
        tar_path = self.make_pg_tar()
        sha = sha256_file(tar_path)
        future_name = f"pg-hot-{fresh_stamp(hours_ago=-2)}-{sha[:12]}.dump.gpg"
        self.encrypt_to_remote(tar_path, future_name)
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["code"], "remote_backup_future")
        self.assertEqual(summary["remote_file"], future_name)
        calls = self.calls_log.read_text(encoding="utf-8")
        self.assertNotIn("ap-pg restore", calls)
        self.assertNotIn("rclone copyto", calls)

    def test_pg_invalid_backend_marker_refuses_exit_2(self) -> None:
        marker_path = self.store_dir / "backend.json"
        for bad in (
            "not json",
            json.dumps({"backend": "postgres"}),
            '{"backend":"sqlite","backend":"sqlite"}',
            json.dumps({"backend": "sqlite", "pad": "a" * 4200}),
            json.dumps({**self.valid_marker, "port": True}),
            json.dumps({**self.valid_marker, "port": "5432"}),
            json.dumps({**self.valid_marker, "domains": []}),
            json.dumps({**self.valid_marker, "domains": [{"name": "work", "pg_schema": "Work"}]}),
            json.dumps(
                {
                    **self.valid_marker,
                    "domains": [
                        {"name": "work", "pg_schema": "work"},
                        {"name": "other", "pg_schema": "work"},
                    ],
                }
            ),
            json.dumps({**self.valid_marker, "password": "secret"}),
        ):
            marker_path.write_text(bad, encoding="utf-8")
            proc = self.run_drill()
            self.assertEqual(proc.returncode, 2, msg=f"marker={bad!r} out={proc.stdout} err={proc.stderr}")
            self.assertFalse(self.calls_log.exists(), "must not invoke external tools on invalid marker")
        marker_path.unlink()
        marker_path.mkdir()
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 2)
        self.assertFalse(self.calls_log.exists())
        marker_path.rmdir()
        marker_path.symlink_to(self.tmp / "missing")
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 2)
        self.assertFalse(self.calls_log.exists())

    def assert_red_drill(self, proc: subprocess.CompletedProcess, code: str, expect_scratch: bool = True) -> dict:
        self.assertEqual(proc.returncode, 1, msg=f"out={proc.stdout} err={proc.stderr}")
        self.assertEqual(list(self.shm_base.glob("ap-restore-drill.*")), [])
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "failed")
        self.assertEqual(summary["code"], code)
        self.assertTrue(summary["eval_run_recorded"])
        ont_body = json.loads(self.ont_body_log.read_text(encoding="utf-8"))
        self.assertEqual(ont_body["parameters"]["passed"], 0)
        self.assertEqual(ont_body["parameters"]["failed"], 1)
        self.assertEqual(ont_body["parameters"]["score_bps"], 0)
        calls = self.calls_log.read_text(encoding="utf-8").splitlines()
        restore_calls = [c for c in calls if c.startswith("ap-pg restore ")]
        drop_calls = [c for c in calls if c.startswith("ap-pg scratch-drop ")]
        if expect_scratch:
            self.assertEqual(len(restore_calls), 1)
            self.assertEqual([c.split()[-1] for c in drop_calls], [restore_calls[0].split()[-1]])
        else:
            self.assertEqual(restore_calls, [])
            self.assertEqual(drop_calls, [])
        return summary

    def test_pg_restored_counts_one_row_less_in_other_table(self) -> None:
        # spec: specs/ap/archive.md#R62
        dumped = {'"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4, '"work"."notes"': 10,
                  '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0}
        restored = [["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4], ["work", "notes", 9],
                    ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0]]
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        summary = self.assert_red_drill(
            self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)}), "restored_counts_differ"
        )
        self.assertEqual(summary["count_differences"], [{"table": '"work"."notes"', "dumped": 10, "restored": 9}])
        self.assertEqual(summary["count_differences_total"], 1)

    def test_pg_restored_counts_one_row_more_in_copy(self) -> None:
        dumped = {'"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4, '"work"."notes"': 10,
                  '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0}
        restored = [["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4], ["work", "notes", 11],
                    ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0]]
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        summary = self.assert_red_drill(
            self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)}), "restored_counts_differ"
        )
        self.assertEqual(summary["count_differences"], [{"table": '"work"."notes"', "dumped": 10, "restored": 11}])
        self.assertEqual(summary["count_differences_total"], 1)

    def test_pg_restored_counts_missing_and_extra_table(self) -> None:
        dumped = {'"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4, '"work"."only_dump"': 2,
                  '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0}
        restored = [["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4], ["work", "only_copy", 7],
                    ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0]]
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        summary = self.assert_red_drill(
            self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)}), "restored_counts_differ"
        )
        self.assertEqual(summary["count_differences"], [
            {"table": '"work"."only_copy"', "dumped": None, "restored": 7},
            {"table": '"work"."only_dump"', "dumped": 2, "restored": None},
        ])
        self.assertEqual(summary["count_differences_total"], 2)

    def test_pg_restored_counts_two_tables_differ(self) -> None:
        dumped = {'"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4, '"work"."t1"': 1, '"work"."t2"': 2,
                  '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0}
        restored = [["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4], ["work", "t1", 10], ["work", "t2", 20],
                    ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0]]
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        summary = self.assert_red_drill(
            self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)}), "restored_counts_differ"
        )
        self.assertEqual(summary["count_differences_total"], 2)
        self.assertEqual(summary["count_differences"], [
            {"table": '"work"."t1"', "dumped": 1, "restored": 10},
            {"table": '"work"."t2"', "dumped": 2, "restored": 20},
        ])

    def test_pg_restored_counts_twelve_tables_capped_at_ten(self) -> None:
        dumped = {'"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4,
                  '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0}
        restored = [["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4],
                    ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0]]
        for i in range(12):
            dumped[f'"work"."t{i:02d}"'] = i
            restored.append(["work", f"t{i:02d}", i + 1])
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        summary = self.assert_red_drill(
            self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)}), "restored_counts_differ"
        )
        self.assertEqual(summary["count_differences_total"], 12)
        self.assertEqual(len(summary["count_differences"]), 10)
        self.assertEqual([d["table"] for d in summary["count_differences"]], [f'"work"."t{i:02d}"' for i in range(10)])

    def test_pg_restored_counts_quoted_table_name(self) -> None:
        dumped = {'"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4, '"My Schema"."Odd Table"': 5,
                  '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0}
        restored = [["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4], ["My Schema", "Odd Table", 5],
                    ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0]]
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        proc = self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)})
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["count_differences"], [])

    def test_pg_restored_counts_dot_in_schema_and_table_name(self) -> None:
        # spec: specs/ap/archive.md#R62
        dumped = {
            '"work"."heads"': 3, '"work"."history"': 5, '"work"."action_log"': 4,
            '"a.b"."c"': 1, '"a"."b.c"': 2,
            '"academy_memory"."heads"': 2, '"academy_memory"."history"': 1, '"academy_memory"."action_log"': 0,
        }
        restored = [
            ["work", "heads", 3], ["work", "history", 5], ["work", "action_log", 4],
            ["a.b", "c", 1], ["a", "b.c", 99],
            ["academy_memory", "heads", 2], ["academy_memory", "history", 1], ["academy_memory", "action_log", 0],
        ]
        tar_path = self.make_pg_tar(counts=dumped)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        lc = make_live_copy_tar(self.tmp / "pg-lc3.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        summary = self.assert_red_drill(
            self.run_drill({"FAKE_RESTORED_TABLES_JSON": json.dumps(restored)}), "restored_counts_differ"
        )
        self.assertEqual(summary["count_differences"], [{"table": '"a"."b.c"', "dumped": 2, "restored": 99}])
        self.assertEqual(summary["count_differences_total"], 1)

    def test_pg_dump_counts_missing_fails_cleanly(self) -> None:
        tar_path = self.make_pg_tar(include_counts=False)
        self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
        self.assert_red_drill(self.run_drill(), "dump_counts_missing", expect_scratch=False)

    def test_pg_dump_counts_invalid_fails_cleanly(self) -> None:
        cases = (
            ("cut_in_half", b'{"schema":1,"database":"cor'),
            ("list_not_object", b'[1, 2, 3]'),
            ("empty_tables", b'{"schema":1,"database":"corpus","tables":{}}'),
            ("negative_count", b'{"schema":1,"database":"corpus","tables":{"work.heads":-1}}'),
            ("text_count", b'{"schema":1,"database":"corpus","tables":{"work.heads":"3"}}'),
        )
        for label, raw in cases:
            with self.subTest(label=label):
                self.calls_log.unlink(missing_ok=True)
                self.ont_body_log.unlink(missing_ok=True)
                for p in self.remote_dir.iterdir():
                    p.unlink()
                tar_path = self.make_pg_tar(counts_bytes=raw)
                self.encrypt_to_remote(tar_path, f"pg-hot-{fresh_stamp()}-{sha256_file(tar_path)[:12]}.dump.gpg")
                self.assert_red_drill(self.run_drill(), "dump_counts_invalid", expect_scratch=False)

    def test_explicit_sqlite_marker_runs_sqlite_drill_path(self) -> None:
        (self.store_dir / "backend.json").write_text(json.dumps({"backend": "sqlite"}), encoding="utf-8")
        db = self.tmp / "work.sqlite"
        make_work_db(db, heads=1, history=1, action_log=1)
        sha = sha256_file(db)
        self.encrypt_to_remote(db, f"work-{fresh_stamp()}-{sha[:12]}.sqlite.gpg")
        lc = make_live_copy_tar(self.tmp / "sqlite-lc.tar.gz")
        self.encrypt_to_remote(lc, f"../vps-live-copy-enc/live-copy-{fresh_stamp()}-{sha256_file(lc)[:12]}.tar.gz.gpg")
        proc = self.run_drill()
        self.assertEqual(proc.returncode, 0, msg=f"out={proc.stdout} err={proc.stderr}")
        summary = json.loads(proc.stdout.strip())
        self.assertEqual(summary["status"], "ok")
        calls = self.calls_log.read_text(encoding="utf-8")
        self.assertNotIn("ap-pg", calls)
        self.assertNotIn("docker", calls)


if __name__ == "__main__":
    unittest.main()
