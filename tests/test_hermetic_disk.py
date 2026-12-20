"""Unit tests for tests/hermetic_disk.py."""
from __future__ import annotations

import json
import os
import sys
import unittest
from pathlib import Path

TESTS_DIR = Path(__file__).resolve().parent
if str(TESTS_DIR) not in sys.path:
    sys.path.insert(0, str(TESTS_DIR))

import hermetic_disk  # noqa: E402


class HermeticDiskTests(unittest.TestCase):
    def test_make_disk_usage_and_bounds(self):
        du = hermetic_disk.make_disk_usage(100, 40, 60)
        self.assertEqual((du.total, du.used, du.free), (100, 40, 60))
        for bad in ((0, 0, 0), (100, -1, 50), (100, 50, -1), (100, 60, 50)):
            with self.subTest(bad=bad):
                with self.assertRaises(ValueError):
                    hermetic_disk.make_disk_usage(*bad)

    def test_make_statvfs_result_10_tuple(self):
        st = hermetic_disk.make_statvfs_result(4096 * 1000, 4096 * 250)
        self.assertIsInstance(st, os.statvfs_result)
        self.assertEqual(len(st), 10)
        self.assertEqual(st.f_frsize * st.f_blocks, 4096 * 1000)
        self.assertEqual(st.f_frsize * st.f_bavail, 4096 * 250)
        with self.assertRaises(ValueError):
            hermetic_disk.make_statvfs_result(100, 200)

    def test_fake_disk_json_round_trip(self):
        raw = hermetic_disk.fake_disk_json(1000, 200, 800)
        self.assertEqual(json.loads(raw), {"total": 1000, "used": 200, "free": 800})


if __name__ == "__main__":
    unittest.main()
