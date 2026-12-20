"""Hermetic unit and security tests for Wave 19B (attestation, auto-prune, downgrade guard, R38)."""
from __future__ import annotations

import base64
import datetime as dt
import gzip
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parents[1]
SCRIPTS = REPO / "scripts"
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))


def _load_script(name: str):
    path = str(SCRIPTS / name)
    loader = importlib.machinery.SourceFileLoader(f"w19b_{name.replace('-', '_')}", path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def _make_manifest_gz(state_dir: Path, aid: str, rows: list[dict]) -> str:
    raw = ("\n".join(json.dumps(r, sort_keys=True) for r in rows) + "\n").encode("utf-8")
    (state_dir / f"{aid}.manifest.gz").write_bytes(gzip.compress(raw))
    return hashlib.sha256(raw).hexdigest()


# spec: specs/ap/archive.md#R50
class TestWave19BAttestRecv(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.state = self.root / "state"
        self.state.mkdir(mode=0o700)
        self.verifiers = self.root / "archive-verifiers.json"
        self.old_env = dict(os.environ)
        os.environ["AP_ARCHIVE_STATE"] = str(self.state)
        os.environ["AP_ARCHIVE_VERIFIERS"] = str(self.verifiers)
        self.mod = _load_script("ap-attest-recv")
        self.applied: list[tuple[str, str, dict]] = []
        self.mod._ONT_APPLY_FN = lambda act, rid, params: (
            self.applied.append((act, rid, params)) or {"status": "ok", "result": {"outcome": "applied"}}
        )

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old_env)
        self.tmp.cleanup()

    def _gen_ed25519(self) -> tuple[Path, str]:
        priv = self.root / "ed25519.pem"
        pub = self.root / "ed25519.pub.pem"
        subprocess.run(
            ["openssl", "genpkey", "-algorithm", "ED25519", "-out", str(priv)],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        subprocess.run(
            ["openssl", "pkey", "-in", str(priv), "-pubout", "-out", str(pub)],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        return priv, pub.read_text(encoding="utf-8")

    def _sign(self, priv: Path, payload: dict) -> str:
        msg = self.mod.canonical_attestation_bytes(payload)
        msg_p = self.root / "msg.bin"
        sig_p = self.root / "sig.bin"
        msg_p.write_bytes(msg)
        subprocess.run(
            ["openssl", "pkeyutl", "-sign", "-inkey", str(priv), "-rawin", "-in", str(msg_p), "-out", str(sig_p)],
            check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        )
        return base64.b64encode(sig_p.read_bytes()).decode("ascii")

    # spec: specs/ap/archive.md#R50
    def test_real_ed25519_submit_and_replay_refused(self):
        if not shutil.which("openssl"):
            self.skipTest("openssl unavailable")
        priv, pub_pem = self._gen_ed25519()
        self.verifiers.write_text(json.dumps({
            "schema_version": 1,
            "verifiers": [{
                "key_id": "pc-key-1",
                "pubkey_pem": pub_pem,
                "not_before": "2020-01-01T00:00:00Z",
                "not_after": "2035-01-01T00:00:00Z",
            }],
        }), encoding="utf-8")
        os.chmod(self.verifiers, 0o644)

        chal = self.mod.issue_challenge()
        payload = {
            "schema": 1,
            "kind": "archive_v2",
            "nonce": chal["nonce"],
            "archive_id": "ont-v2-frozen-test-1",
            "archive_class": "ont-v2-frozen",
            "pipeline_digest": "c" * 64,
            "manifest_sha256": "a" * 64,
            "ciphertext_sha256": "b" * 64,
            "recipient_keyid": "0123456789ABCDEF",
            "verifier_host": "local-pc",
            "verifier_key_id": "pc-key-1",
            "verified_at": "2026-12-20T06:00:00Z",
        }
        payload["signature"] = self._sign(priv, payload)
        res = self.mod.submit_attestation(json.dumps(payload).encode("utf-8"))
        self.assertEqual(res["status"], "ok")
        self.assertEqual(res["action_type"], "record_restore_attestation")
        self.assertEqual(len(self.applied), 1)
        self.assertEqual(self.applied[0][2]["archive"]["native_key"], "ont-v2-frozen-test-1")

        # Replaying the exact same nonce MUST fail closed.
        with self.assertRaises(self.mod.RecvError) as ctx:
            self.mod.submit_attestation(json.dumps(payload).encode("utf-8"))
        self.assertEqual(ctx.exception.code, "nonce_replayed")

    def test_expired_verifier_and_wildcard_keyid_refused(self):
        self.verifiers.write_text(json.dumps({
            "schema_version": 1,
            "verifiers": [{
                "key_id": "pc-exp",
                "pubkey": "00" * 32,
                "not_before": "2020-01-01T00:00:00Z",
                "not_after": "2021-01-01T00:00:00Z",
            }],
        }), encoding="utf-8")
        os.chmod(self.verifiers, 0o644)
        chal = self.mod.issue_challenge()
        base = {
            "schema": 1, "kind": "key_canary", "nonce": chal["nonce"],
            "archive_id": None, "archive_class": "evals-gt7d",
            "pipeline_digest": "c" * 64, "manifest_sha256": "a" * 64, "ciphertext_sha256": "b" * 64,
            "recipient_keyid": "0123456789ABCDEF", "verifier_host": "pc", "verifier_key_id": "pc-exp",
            "verified_at": "2026-12-20T06:00:00Z", "signature": base64.b64encode(b"x" * 64).decode("ascii"),
        }
        with self.assertRaises(self.mod.RecvError) as ctx:
            self.mod.submit_attestation(json.dumps(base).encode("utf-8"))
        self.assertEqual(ctx.exception.code, "verifier_key_expired")

        bad_kid = dict(base, recipient_keyid="0000000000000000")
        with self.assertRaises(self.mod.RecvError) as ctx2:
            self.mod.submit_attestation(json.dumps(bad_kid).encode("utf-8"))
        self.assertEqual(ctx2.exception.code, "wildcard_keyid")


# spec: specs/ap/archive.md#R51
class TestWave19BAutoPrune(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.root = Path(self.tmp.name)
        self.state = self.root / "state"
        self.state.mkdir(mode=0o700)
        self.prot = self.root / "protected-worktrees.json"
        self.prot_dir = self.root / "protected-wt"
        self.prot_dir.mkdir()
        self.prot.write_text(json.dumps({
            "schema_version": 1,
            "source_hold": "test",
            "updated_at": "2026-12-20T00:00:00Z",
            "paths": [str(self.prot_dir)],
        }), encoding="utf-8")
        self.old_env = dict(os.environ)
        os.environ["AP_PROTECTED_WORKTREES"] = str(self.prot)
        self.mod = _load_script("ap-disk-auto-prune")
        self.ap_arch = _load_script("ap-archive")
        self.denylist = self.mod.ap_storage_denylist.build_protected_state(manifest_path=str(self.prot))

    def tearDown(self):
        os.environ.clear()
        os.environ.update(self.old_env)
        self.tmp.cleanup()

    # spec: specs/ap/archive.md#R51
    def test_kill_sentinel_halts_before_store(self):
        sent = self.root / "auto-prune.kill"
        sent.write_text("", encoding="utf-8")
        called = []
        self.mod._ONT_FN = lambda *a, **k: (called.append(a) or (0, {}))
        summary, rc = self.mod.run(mode="dry_run", state_dir_override=str(self.state), kill_sentinel=str(sent))
        self.assertEqual(rc, 2)
        self.assertEqual(summary["skipped_reasons"].get("kill_switch_active"), 1)
        self.assertEqual(called, [])

    def test_legacy_parity_vs_state_divergent(self):
        log_leg = {"id": "a1", "class": "evals-gt7d", "state": "verified", "md5": "d" * 32, "remote_bytes": 10, "sha256": "a" * 64}
        pg_leg = {"archive_class": "evals-gt7d", "state": "verified", "md5": "d" * 32, "remote_bytes": 10, "sha256": "a" * 64}
        ok, missing, code = self.mod.check_parity_with_legacy(log_leg, pg_leg)
        self.assertTrue(ok)
        self.assertIsNone(code)
        self.assertEqual(set(missing), {"ciphertext_sha256", "recipient_keyid", "pipeline_digest"})

        pg_bad = dict(pg_leg, md5="f" * 32)
        ok2, _m2, code2 = self.mod.check_parity_with_legacy(log_leg, pg_bad)
        self.assertFalse(ok2)
        self.assertEqual(code2, "state_divergent")

        # V2 attestation upgrades PG17 from verified -> restorable with attestation_id (allowed!).
        pg_att = dict(pg_leg, state="restorable", attestation_id="att-v2-1")
        ok3, _m3, code3 = self.mod.check_parity_with_legacy(log_leg, pg_att)
        self.assertTrue(ok3)
        self.assertIsNone(code3)

    def test_search_all_reads_head_and_loader_loads_ap_archive(self):
        ap_mod = self.mod._load_ap_archive_module()
        self.assertTrue(hasattr(ap_mod, "parse_openpgp_ciphertext"))
        self.mod._ONT_FN = lambda args, body: (0, {
            "status": "ok",
            "result": {
                "objects": [{
                    "id": {"object_type": "offload_archive", "namespace": {}, "native_key": "a1"},
                    "title": "evals-gt7d",
                    "head": {"revision": "rev-42", "fields": {"state": {"value": "verified"}}},
                }],
                "continuation": None,
            },
        })
        rows = self.mod._search_all("offload_archive")
        self.assertEqual(len(rows), 1)
        self.assertEqual(rows[0]["state"], "verified")
        self.assertEqual(rows[0]["_revision"], "rev-42")

    def test_denylist_blocks_forged_manifest_targeting_protected_dir(self):
        target = self.prot_dir / "precious.txt"
        target.write_text("keep me", encoding="utf-8")
        st = os.stat(target)
        row = {
            "path": str(target).lstrip("/"),
            "size": st.st_size,
            "mtime_ns": st.st_mtime_ns,
            "ctime_ns": st.st_ctime_ns,
            "st_ino": st.st_ino,
            "sha256": hashlib.sha256(b"keep me").hexdigest(),
        }
        ok, code = self.mod._unlink_verified_file(row["path"], row, True, self.denylist)
        self.assertFalse(ok)
        self.assertTrue(code.startswith("protected:"), code)
        self.assertTrue(target.exists())

    def test_v1_full_sha256_detects_same_mtime_content_swap(self):
        f = self.root / "data.bin"
        f.write_bytes(b"aaaa")
        st = os.stat(f)
        # Lie about sha256 while keeping size/mtime_ns/ctime_ns/st_ino identical.
        row = {
            "path": str(f).lstrip("/"),
            "size": st.st_size,
            "mtime_ns": st.st_mtime_ns,
            "ctime_ns": st.st_ctime_ns,
            "st_ino": st.st_ino,
            "sha256": hashlib.sha256(b"bbbb").hexdigest(),
        }
        ok, code = self.mod._unlink_verified_file(row["path"], row, True, self.denylist)
        self.assertFalse(ok)
        self.assertEqual(code, "kept_changed")
        self.assertTrue(f.exists())

    def test_legacy_manifest_without_ino_forces_sha256_check(self):
        f = self.root / "legacy.bin"
        f.write_bytes(b"xxxx")
        st = os.stat(f)
        row = {
            "path": str(f).lstrip("/"),
            "size": st.st_size,
            "mtime_ns": st.st_mtime_ns,
            "sha256": hashlib.sha256(b"yyyy").hexdigest(),
        }
        # Even when require_full_sha256=False, missing st_ino/ctime_ns forces sha256!
        ok, code = self.mod._unlink_verified_file(row["path"], row, False, self.denylist)
        self.assertFalse(ok)
        self.assertEqual(code, "kept_changed")
        self.assertTrue(f.exists())

    def test_unlink_verified_file_deletes_clean_file_ignoring_own_ffd(self):
        # R7: use scratch AP_ARCHIVE_PROC so non-root CI runners never hit EACCES on /proc/<root-pid>/fd.
        proc_dir = self.root / "proc"
        (proc_dir / str(os.getpid()) / "fd").mkdir(parents=True)
        os.environ["AP_ARCHIVE_PROC"] = str(proc_dir)
        f = self.root / "clean.bin"
        payload = b"clean-bytes-123"
        f.write_bytes(payload)
        st = os.stat(f)
        row = {
            "path": str(f).lstrip("/"),
            "size": st.st_size,
            "mtime_ns": st.st_mtime_ns,
            "ctime_ns": st.st_ctime_ns,
            "st_ino": st.st_ino,
            "sha256": hashlib.sha256(payload).hexdigest(),
        }
        ok, code = self.mod._unlink_verified_file(row["path"], row, True, self.denylist)
        self.assertTrue(ok, code)
        self.assertEqual(code, "deleted")
        self.assertFalse(f.exists())

    def test_ap_archive_forwards_wave19a_tee_metadata_params(self):
        rec = {
            "id": "evals-gt7d-older-7d-20261220T000000Z-12345678",
            "class": "evals-gt7d",
            "state": "verified",
            "sha256": "a" * 64,
            "md5": "d" * 32,
            "remote_bytes": 100,
            "remote_id": "rid",
            "ciphertext_sha256": "b" * 64,
            "recipient_keyid": "0123456789ABCDEF",
            "pipeline_digest": "c" * 64,
        }
        params = self.ap_arch.archive_params_from_rec(rec)
        self.assertEqual(params.get("ciphertext_sha256"), "b" * 64)
        self.assertEqual(params.get("recipient_keyid"), "0123456789ABCDEF")
        self.assertEqual(params.get("pipeline_digest"), "c" * 64)

    def test_wildcard_keyid_and_tag9_sed_refused_in_remote_stream(self):
        # Construct old-format tag 9 SED packet header (0xA4 = 10100100 -> tag 9)
        tag9 = bytes([0xA4, 0x05]) + b"hello"
        self.mod._RCLONE_STREAM_FN = lambda _obj: tag9
        ok, code, _ = self.mod.verify_remote_ciphertext_epipe_safe("r:obj", None, len(tag9), ["0123456789ABCDEF"], self.ap_arch)
        self.assertFalse(ok)
        self.assertEqual(code, "unsafe_packet_type")

        # v3 PKESK with wildcard keyid 0000000000000000 + tag 18 SEIPD
        pkesk_body = bytes([3]) + (b"\x00" * 8) + bytes([1, 0, 1])
        pkt = bytes([0xC1, len(pkesk_body)]) + pkesk_body + bytes([0xD2, 0x04, 1, 0, 0, 0])
        self.mod._RCLONE_STREAM_FN = lambda _obj: pkt
        ok2, code2, _ = self.mod.verify_remote_ciphertext_epipe_safe("r:obj", None, len(pkt), ["0123456789ABCDEF"], self.ap_arch)
        self.assertFalse(ok2)
        self.assertEqual(code2, "wildcard_keyid")

    def test_r38_zero_remote_delete_across_wave19_scripts(self):
        bad_re = re.compile(r"\brclone\s+(delete|deletefile|purge|moveto|rmdir)\b")
        for fname in ("ap-archive", "ap-disk-archive-hook", "ap-disk-auto-prune", "ap-attest-recv", "ap-archive-pc-verify", "ap-local-hygiene"):
            text = (SCRIPTS / fname).read_text(encoding="utf-8")
            self.assertIsNone(bad_re.search(text), f"R38 violation in {fname}")

    def test_ci_schema_downgrade_guard_rejects_downgrade(self):
        guard_path = REPO / "ci" / "check-schema-downgrade.py"
        spec = importlib.util.spec_from_file_location("csd", str(guard_path))
        assert spec and spec.loader
        mod = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(mod)
        # Hermetic scratch git repo (no dependency on origin/main or live REPO refs).
        schema_repo = self.root / "schema_repo"
        schema_file = schema_repo / "ontology" / "work.schema.json"
        schema_file.parent.mkdir(parents=True)
        git_env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        git = lambda *args: subprocess.run(
            ["git", "-C", str(schema_repo), *args],
            check=True,
            capture_output=True,
            text=True,
            env=git_env,
        )
        git("init")
        git("config", "user.name", "test")
        git("config", "user.email", "test@example.com")
        schema_file.write_text('{"version": 58}', encoding="utf-8")
        git("add", "ontology/work.schema.json")
        git("commit", "-m", "v58")
        schema_file.write_text('{"version": 59}', encoding="utf-8")
        git("add", "ontology/work.schema.json")
        git("commit", "-m", "v59")
        # Forward 58 -> 59 passes.
        ok, msg = mod.check(schema_repo, "HEAD~1")
        self.assertTrue(ok, msg)
        # Working-tree downgrade 58 -> 57 is refused.
        schema_file.write_text('{"version": 57}', encoding="utf-8")
        ok2, msg2 = mod.check(schema_repo, "HEAD~1")
        self.assertFalse(ok2, msg2)
        self.assertIn("REFUSED downgrade", msg2)
        # CLI requires --base-ref (no moving origin/main default).
        cli = subprocess.run(
            [sys.executable, "-I", "-B", str(guard_path), str(schema_repo)],
            capture_output=True,
            text=True,
        )
        self.assertNotEqual(cli.returncode, 0, cli.stdout + cli.stderr)


if __name__ == "__main__":
    unittest.main()
