"""Hermetic disk-usage helpers for unit tests (Wave 15).

Provides deterministic `os.statvfs_result` 10-tuple and `disk_usage` namedtuple
values plus `AP_STORAGE_FAKE_DISK_JSON` payloads so tests never depend on live
host free disk space.
"""
from __future__ import annotations

from collections import namedtuple
import json
import os

DiskUsage = namedtuple("usage", ["total", "used", "free"])


def make_disk_usage(total: int, used: int, free: int) -> DiskUsage:
    """Validate bounds and return a local `usage(total, used, free)` namedtuple."""
    if (
        type(total) is not int
        or type(used) is not int
        or type(free) is not int
        or total <= 0
        or used < 0
        or free < 0
        or used + free > total
    ):
        raise ValueError(f"invalid disk usage bounds: total={total} used={used} free={free}")
    return DiskUsage(total, used, free)


def make_statvfs_result(total: int, free: int, block_size: int = 4096) -> os.statvfs_result:
    """Construct a valid 10-tuple `os.statvfs_result` matching `total` and `free` bytes."""
    if total <= 0 or free < 0 or free > total or block_size <= 0:
        raise ValueError(f"invalid statvfs bounds: total={total} free={free} block_size={block_size}")
    blocks = total // block_size
    bfree = free // block_size
    return os.statvfs_result((
        block_size,  # f_bsize
        block_size,  # f_frsize
        blocks,      # f_blocks
        bfree,       # f_bfree
        bfree,       # f_bavail
        1_000_000,   # f_files
        900_000,     # f_ffree
        900_000,     # f_favail
        0,           # f_flag
        255,         # f_namemax
    ))


def fake_disk_json(total: int, used: int, free: int) -> str:
    """Serialize a validated `AP_STORAGE_FAKE_DISK_JSON` payload."""
    du = make_disk_usage(total, used, free)
    return json.dumps({"total": du.total, "used": du.used, "free": du.free})
