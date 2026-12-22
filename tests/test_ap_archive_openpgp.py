#!/usr/bin/env python3
"""The upload stream of scripts/ap-archive with a real gpg, and the error codes the hook keeps."""
import importlib.machinery
import importlib.util
import os
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path
from unittest import mock

SCRIPTS = Path(__file__).resolve().parent.parent / "scripts"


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


if __name__ == "__main__":
    unittest.main()
