#!/usr/bin/env python3
"""Regression tests for PR #890 Round 3 fixes: backfill tri-state check, unique <=64B request IDs, and use_word fail-closed."""
import importlib.machinery
import importlib.util
import json
import os
import unittest
from unittest import mock

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))


def load_script(name, rel):
    path = os.path.join(REPO, rel)
    loader = importlib.machinery.SourceFileLoader(name, path)
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


ap_archive = load_script("ap_archive", "scripts/ap-archive")
backfill = load_script("ap_archive_backfill", "scripts/ap-archive-backfill")


class FakeProc:
    def __init__(self, payload):
        self.stdout = json.dumps(payload).encode("utf-8")
        self.stderr = b""
        self.returncode = 0


class Work56ArchiveRegressionTest(unittest.TestCase):
    def test_all_8_record_request_ids_unique_and_bounded(self):
        states = ["uploading", "abandoned", "uploaded", "verified", "restorable", "planned", "pruned", "closed"]
        rid = "session-records-older-14d-20261219T144415Z-58daa2d2"
        ids = [ap_archive._bounded_req_id("ar-", rid, f"-{st}") for st in states]
        self.assertEqual(len(set(ids)), len(states))
        self.assertTrue(all(len(x) <= 64 for x in ids))

    def test_backfill_existing_state_tri_state(self):
        rid = "rebuildable-older-3d-20261219T143333Z-b666bca0"
        with mock.patch.object(backfill.subprocess, "run", return_value=FakeProc({"status": "ok", "result": {"objects": []}})):
            self.assertEqual(backfill.existing_state(rid, {}), ("absent", None))
        with mock.patch.object(backfill.subprocess, "run", return_value=FakeProc({"status": "refused", "code": "unavailable"})):
            self.assertEqual(backfill.existing_state(rid, {}), ("absent", None))
        with mock.patch.object(backfill.subprocess, "run", return_value=FakeProc({"status": "refused", "code": "store_unavailable"})):
            self.assertEqual(backfill.existing_state(rid, {}), ("error", None))
        with mock.patch.object(backfill.subprocess, "run", side_effect=OSError("boom")):
            self.assertEqual(backfill.existing_state(rid, {}), ("error", None))
        found = {
            "status": "ok",
            "result": {
                "objects": [{
                    "head": "r1#0",
                    "observations": [{"revision": "r1#0", "fields": {"state": {"value": "planned"}}}],
                }]
            },
        }
        with mock.patch.object(backfill.subprocess, "run", return_value=FakeProc(found)):
            self.assertEqual(backfill.existing_state(rid, {}), ("present", "planned"))
        no_obs = {"status": "ok", "result": {"objects": [{"head": "r1#0", "observations": []}]}}
        with mock.patch.object(backfill.subprocess, "run", return_value=FakeProc(no_obs)):
            self.assertEqual(backfill.existing_state(rid, {}), ("present", None))

    def test_use_word_fails_closed_when_schema_or_state_unreadable(self):
        rec = {
            "id": "session-records-older-14d-20261219T144415Z-58daa2d2",
            "class": "session-records",
            "client": "ap-archive",
            "agent": "ap-archive",
            "owner_word": {"object_type": "owner_word", "namespace": {"instance": "vps://palantirkc", "account": "root"}, "native_key": "w-1"},
        }
        state = mock.MagicMock()
        with mock.patch.dict(os.environ, {"AP_ARCHIVE_RECORD": "1"}, clear=False):
            os.environ.pop("AP_ARCHIVE_WORK56", None)
            with mock.patch.object(ap_archive, "live_archive_state", return_value=(None, None, False)):
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1")
                self.assertEqual(ctx.exception.code, "word_use_refused")
            with mock.patch.object(ap_archive, "live_archive_state", return_value=("closed", 56, False)) as m_probe_closed:
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1")
                self.assertEqual(ctx.exception.code, "word_use_refused")
                self.assertEqual(m_probe_closed.call_count, 1)
            with mock.patch.object(ap_archive, "live_archive_state", return_value=(None, 56, False)) as m_probe:
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1")
                self.assertEqual(ctx.exception.code, "word_use_refused")
                self.assertEqual(m_probe.call_count, 1)
            with mock.patch.object(ap_archive, "live_archive_state", return_value=(None, 56, False)):
                with self.assertRaises(ap_archive.Stop) as ctx:
                    ap_archive.use_word(state, rec, "s-1", schema_ver=56)
                self.assertEqual(ctx.exception.code, "word_use_refused")


if __name__ == "__main__":
    unittest.main()
