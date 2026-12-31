#!/usr/bin/env python3
"""Read distinct pupil rows from the live Academy store named by backend.json.

Shared by scripts/ap-pupil-terms and scripts/ap-live-copy. Loads read_backend_marker
and pg_query_unix from scripts/ap-storage-check beside this file without copying either.
Never falls back between SQLite and PostgreSQL, never opens the SQLite file when
backend.json names PostgreSQL, and never includes a key, name, or row in any error.
"""
from __future__ import annotations

import importlib.machinery
import importlib.util
import json
import os
import sqlite3
import stat
from collections.abc import Callable
from pathlib import Path

HERE = os.path.dirname(os.path.realpath(__file__))
_STORAGE_CHECK = None


class PupilStoreError(Exception):
    """Store read refusal carrying only a safe error code."""

    def __init__(self, code: str) -> None:
        super().__init__(code)
        self.code = code


def _load_storage_check():
    global _STORAGE_CHECK
    if _STORAGE_CHECK is not None:
        return _STORAGE_CHECK
    path = os.path.join(HERE, "ap-storage-check")
    try:
        loader = importlib.machinery.SourceFileLoader("ap_storage_check", path)
        spec = importlib.util.spec_from_loader(loader.name, loader)
        if spec is None:
            raise PupilStoreError("store_unreadable")
        module = importlib.util.module_from_spec(spec)
        loader.exec_module(module)
    except PupilStoreError:
        raise
    except Exception:
        raise PupilStoreError("store_unreadable") from None
    _STORAGE_CHECK = module
    return module


def _quote_ident(name: str) -> str:
    return '"' + name.replace('"', '""') + '"'


def read_store_marker(store_dir: Path) -> dict[str, object]:
    """Read and validate <store_dir>/backend.json using ap-storage-check."""
    sc = _load_storage_check()
    try:
        return sc.read_backend_marker(store_dir)
    except sc.BackendMarkerError:
        raise PupilStoreError("store_moved") from None
    except (OSError, ValueError, TypeError):
        raise PupilStoreError("store_moved") from None


def _marker_changed(store_dir: Path, expected: dict[str, object]) -> bool:
    try:
        return read_store_marker(store_dir) != expected
    except PupilStoreError:
        return True


def _parse_rows(raw_rows: list[object]) -> list[tuple[str, dict[str, object]]]:
    rows: list[tuple[str, dict[str, object]]] = []
    seen: set[tuple[str, str]] = set()
    for raw in raw_rows:
        if not isinstance(raw, (list, tuple)) or len(raw) != 2:
            raise PupilStoreError("store_unreadable")
        key, fields_raw = raw
        if not isinstance(key, str) or not isinstance(fields_raw, str):
            raise PupilStoreError("store_unreadable")
        try:
            fields = json.loads(fields_raw)
        except (ValueError, TypeError):
            raise PupilStoreError("store_unreadable") from None
        if not isinstance(fields, dict):
            raise PupilStoreError("store_unreadable")
        canonical = json.dumps(
            fields, sort_keys=True, ensure_ascii=False, separators=(",", ":")
        )
        dedup_key = (key, canonical)
        if dedup_key in seen:
            continue
        seen.add(dedup_key)
        rows.append((key, fields))
    return rows


def _wal_exists(wal_path: Path) -> bool:
    try:
        os.lstat(wal_path)
        return True
    except FileNotFoundError:
        return False
    except OSError:
        raise PupilStoreError("store_unreadable") from None


def _stat_sqlite_file(academy_db: Path) -> tuple[int, int, int]:
    try:
        st = os.lstat(academy_db)
    except OSError:
        raise PupilStoreError("store_unreadable") from None
    if stat.S_ISLNK(st.st_mode) or not stat.S_ISREG(st.st_mode):
        raise PupilStoreError("store_unreadable")
    return (st.st_ino, st.st_size, st.st_mtime_ns)


def _sqlite_state_matches(
    academy_db: Path, wal_path: Path, expected: tuple[int, int, int]
) -> bool:
    try:
        return (
            _stat_sqlite_file(academy_db) == expected
            and not _wal_exists(wal_path)
        )
    except PupilStoreError:
        return False


def _read_sqlite_rows(academy_db: Path) -> list[object]:
    query = (
        "SELECT key, fields FROM history WHERE type='student' "
        "UNION SELECT key, fields FROM heads WHERE type='student'"
    )
    return read_sqlite(academy_db, lambda con: con.execute(query).fetchall())


def read_sqlite(academy_db: Path, read: Callable[[sqlite3.Connection], list[object]]) -> list[object]:
    """What `read` takes from a SQLite file that another process may write meanwhile."""
    wal_path = Path(f"{academy_db}-wal")
    for _ in range(3):
        before = _stat_sqlite_file(academy_db)
        has_wal = _wal_exists(wal_path)
        con = None
        try:
            uri = academy_db.resolve().as_uri()
            if has_wal:
                # When -shm is missing beside -wal, mode=ro may create -shm.
                uri = f"{uri}?mode=ro"
            else:
                uri = f"{uri}?mode=ro&immutable=1"
            con = sqlite3.connect(uri, uri=True, timeout=5.0)
            rows = read(con)
        except (sqlite3.Error, OSError, ValueError, TypeError):
            if not has_wal and not _sqlite_state_matches(academy_db, wal_path, before):
                continue
            raise PupilStoreError("store_unreadable") from None
        finally:
            if con is not None:
                con.close()
        if has_wal or _sqlite_state_matches(academy_db, wal_path, before):
            return rows
    raise PupilStoreError("store_unreadable")


def _read_pg_rows(marker: dict[str, object], domain: str) -> list[object]:
    sc = _load_storage_check()
    domains = marker.get("domains")
    if not isinstance(domains, dict):
        raise PupilStoreError("store_moved")
    pg_schema = domains.get(domain)
    if not isinstance(pg_schema, str) or not pg_schema:
        raise PupilStoreError("store_unreadable")
    quoted_schema = _quote_ident(pg_schema)
    sql = (
        f'SELECT key, fields::text FROM {quoted_schema}."history" WHERE type = \'student\' '
        f'UNION SELECT key, fields::text FROM {quoted_schema}."heads" WHERE type = \'student\''
    )
    try:
        return sc.pg_query_unix(
            marker["socket_dir"],
            marker["port"],
            marker["user"],
            marker["database"],
            sql,
        )
    except (sc.PgQueryError, OSError, KeyError, TypeError, ValueError):
        raise PupilStoreError("store_unreadable") from None


def pupil_rows(academy_db: Path) -> tuple[str, list[tuple[str, dict[str, object]]]]:
    """Return (store, distinct (key, fields_dict) student rows) from the live store."""
    academy_db = Path(academy_db)
    store_dir = academy_db.parent
    marker_before = read_store_marker(store_dir)
    backend = marker_before.get("backend")

    try:
        if backend == "sqlite":
            raw_rows = _read_sqlite_rows(academy_db)
        elif backend == "postgresql":
            raw_rows = _read_pg_rows(marker_before, academy_db.stem)
        else:
            raise PupilStoreError("store_moved")
    except PupilStoreError as exc:
        if exc.code == "store_unreadable" and _marker_changed(store_dir, marker_before):
            raise PupilStoreError("store_moved") from None
        raise

    marker_after = read_store_marker(store_dir)
    if marker_after != marker_before:
        raise PupilStoreError("store_moved")

    rows = _parse_rows(raw_rows)
    if not rows:
        raise PupilStoreError("store_empty")
    return str(backend), rows
