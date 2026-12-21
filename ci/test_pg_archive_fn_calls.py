"""Unit tests for scripts/ap-pg-archive-fn-calls and its systemd units."""
from __future__ import annotations

import gzip
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import re
import socket
import struct
import subprocess
import sys
import tempfile
import threading
import unittest
from contextlib import redirect_stdout
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "scripts/ap-pg-archive-fn-calls"
SERVICE = REPO / "deploy/ap-pg-archive-fn-calls.service"
TIMER = REPO / "deploy/ap-pg-archive-fn-calls.timer"


def _load_module():
    loader = importlib.machinery.SourceFileLoader("ap_pg_archive_fn_calls", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    assert spec is not None
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


MOD = _load_module()


def _make_row(
    seq: int,
    called_at: int,
    *,
    function: str = "fn_a",
    params_sha: str = "p1",
    outcome: str = "answered",
    code: str | None = None,
    answer: str | None = '{"v":1}',
    answer_sha: str | None = "h1",
    action_seq: int | None = None,
) -> dict:
    if outcome == "refused":
        code = code or "not_granted"
        answer = None
        answer_sha = None
    return {
        "seq": seq,
        "function": function,
        "kind": "sql",
        "schema_version": 1,
        "schema_sha256": "s" * 64,
        "text_sha256": "t" * 64,
        "actor": '{"principal":"uid:0"}',
        "called_at": called_at,
        "parameters_sha256": params_sha,
        "outcome": outcome,
        "code": code,
        "answer": answer,
        "answer_sha256": answer_sha,
        "elapsed_ms": 5,
        "action_seq": action_seq,
    }


def _row_digest(rec: dict) -> str:
    arr = [rec.get(c) for c in MOD.FN_CALLS_COLS]
    return hashlib.md5(json.dumps(arr, separators=(",", ":")).encode("utf-8")).hexdigest()


def _encode_pg_msg(tag: bytes, payload: bytes) -> bytes:
    return tag + struct.pack("!i", len(payload) + 4) + payload


def _encode_data_row(values: list[str | None]) -> bytes:
    parts = [struct.pack("!h", len(values))]
    for v in values:
        if v is None:
            parts.append(struct.pack("!i", -1))
        else:
            b = v.encode("utf-8")
            parts.append(struct.pack("!i", len(b)) + b)
    return _encode_pg_msg(b"D", b"".join(parts))


def _encode_cmd_complete(tag: str) -> bytes:
    return _encode_pg_msg(b"C", tag.encode("ascii") + b"\0")


def _encode_ready(state: bytes = b"I") -> bytes:
    return _encode_pg_msg(b"Z", state)


def _write_backend_json(store_dir: Path, socket_dir: str, port: int = 5432, domain: str = "work", pg_schema: str = "work") -> None:
    payload = {
        "backend": "postgresql",
        "socket_dir": socket_dir,
        "port": port,
        "database": "corpus",
        "user": "ont_engine",
        "domains": [{"name": domain, "pg_schema": pg_schema}],
    }
    (store_dir / "backend.json").write_text(json.dumps(payload), encoding="utf-8")


class FakePgConn:
    """In-memory mock matching the exact SQL queries emitted by ap-pg-archive-fn-calls."""

    def __init__(self, rows: list[dict], *, fail_staging_query: bool = False, corrupt_staging_digest: bool = False, drop_staging_row: bool = False, mutate_before_delete: dict[int, str] | None = None, post_snapshot_rows: list[dict] | None = None):
        self.rows = [dict(r) for r in rows]
        self.queries: list[str] = []
        self.last_rowcount = 0
        self.in_tx = False
        self.snapshot_rows: list[dict] | None = None
        self.stage_rows: list[dict] = []
        self.fail_staging_query = fail_staging_query
        self.corrupt_staging_digest = corrupt_staging_digest
        self.drop_staging_row = drop_staging_row
        self.mutate_before_delete = mutate_before_delete or {}
        self.post_snapshot_rows = post_snapshot_rows or []
        self._injected_post_snapshot = False

    def _active_rows(self) -> list[dict]:
        return self.snapshot_rows if self.snapshot_rows is not None else self.rows

    def query(self, sql: str) -> list[list[str | None]]:
        norm = " ".join(sql.split())
        self.queries.append(norm)
        self.last_rowcount = 0

        if norm.startswith("BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"):
            self.in_tx = True
            self.snapshot_rows = [dict(r) for r in self.rows]
            # Simulate a stalled/concurrent MVCC writer committing new rows after snapshot start.
            if self.post_snapshot_rows and not self._injected_post_snapshot:
                self.rows.extend(dict(r) for r in self.post_snapshot_rows)
                self._injected_post_snapshot = True
            return []
        if norm == "BEGIN":
            self.in_tx = True
            return []
        if norm == "COMMIT":
            self.in_tx = False
            self.snapshot_rows = None
            return []
        if norm == "ROLLBACK":
            self.in_tx = False
            self.snapshot_rows = None
            self.stage_rows = []
            return []

        if norm.startswith("SELECT COALESCE(MAX(seq), 0) FROM"):
            rows = self._active_rows()
            m = max((r["seq"] for r in rows), default=0)
            return [[str(m)]]

        if norm.startswith("SELECT DISTINCT ON (function, parameters_sha256) seq"):
            best: dict[tuple[str, str], int] = {}
            for r in self._active_rows():
                if r["outcome"] == "answered":
                    key = (r["function"], r["parameters_sha256"])
                    if key not in best or r["seq"] > best[key]:
                        best[key] = r["seq"]
            return [[str(s)] for s in sorted(best.values())]

        if norm.startswith("SELECT DISTINCT ON (answer_sha256) seq"):
            best_b: dict[str, int] = {}
            for r in self._active_rows():
                if r["answer"] is not None and r["answer_sha256"] is not None:
                    key = r["answer_sha256"]
                    if key not in best_b or r["seq"] > best_b[key]:
                        best_b[key] = r["seq"]
            return [[str(s)] for s in sorted(best_b.values())]

        if "WHERE answer IS NULL AND answer_sha256 IS NOT NULL" in norm:
            m = re.search(r"called_at >= (\d+) OR seq > (\d+)", norm)
            assert m is not None
            cutoff, max_seq = int(m.group(1)), int(m.group(2))
            return [
                [
                    str(r["seq"]),
                    r["answer_sha256"],
                    "t" if (r["called_at"] >= cutoff or r["seq"] > max_seq) else "f",
                ]
                for r in sorted(self._active_rows(), key=lambda x: x["seq"])
                if r["answer"] is None and r["answer_sha256"] is not None
            ]

        if "(called_at < " in norm and "AND seq <= " in norm and "WHERE answer IS NOT NULL AND answer_sha256 IS NOT NULL" in norm:
            m = re.search(r"called_at < (\d+) AND seq <= (\d+)", norm)
            assert m is not None
            cutoff, max_seq = int(m.group(1)), int(m.group(2))
            return [
                [str(r["seq"]), r["answer_sha256"], "t" if (r["called_at"] < cutoff and r["seq"] <= max_seq) else "f"]
                for r in sorted(self._active_rows(), key=lambda x: x["seq"])
                if r["answer"] is not None and r["answer_sha256"] is not None
            ]

        if "AS row_digest FROM" in norm:
            m = re.search(r"called_at < (\d+) AND seq <= (\d+)", norm)
            assert m is not None
            cutoff, max_seq = int(m.group(1)), int(m.group(2))
            out = []
            for r in sorted(self._active_rows(), key=lambda x: x["seq"]):
                if r["called_at"] < cutoff and r["seq"] <= max_seq:
                    vals = [None if r.get(c) is None else str(r.get(c)) for c in MOD.FN_CALLS_COLS]
                    vals.append(_row_digest(r))
                    out.append(vals)
            return out

        if norm.startswith("CREATE TEMP TABLE _ap_fn_calls_stage"):
            self.stage_rows = []
            return []

        if norm.startswith("INSERT INTO _ap_fn_calls_stage"):
            if self.fail_staging_query:
                raise MOD.PgQueryError("sqlstate_23505", "duplicate key value violates unique constraint")
            # Parse inserted rows from our staging snapshot for mock verification.
            # Extract seq values accurately; store full dict matched by source rows.
            for m in re.finditer(r"\((\d+),\s*'([^']*)'", norm):
                seq = int(m.group(1))
                src = next((r for r in self.rows if r["seq"] == seq), None)
                if src is not None:
                    self.stage_rows.append(dict(src))
            return []

        if norm.startswith("SELECT seq, answer_sha256, md5(json_build_array"):
            if self.drop_staging_row and self.stage_rows:
                self.stage_rows = self.stage_rows[:-1]
            out = []
            for r in sorted(self.stage_rows, key=lambda x: x["seq"]):
                digest = _row_digest(r)
                if self.corrupt_staging_digest:
                    digest = "0" * 32
                out.append([str(r["seq"]), r["answer_sha256"], digest])
            return out

        if norm.startswith("DELETE FROM ") and "USING (VALUES " in norm:
            # Apply simulated concurrent row mutations before delete.
            for seq, new_answer in self.mutate_before_delete.items():
                for r in self.rows:
                    if r["seq"] == seq:
                        r["answer"] = new_answer
            pairs = [(int(s), d) for s, d in re.findall(r"\((\d+)::bigint,\s*'([0-9a-f]{32})'::text\)", norm)]
            pair_map = dict(pairs)
            kept = []
            deleted = 0
            for r in self.rows:
                want_digest = pair_map.get(r["seq"])
                if want_digest is not None and _row_digest(r) == want_digest:
                    deleted += 1
                else:
                    kept.append(r)
            self.rows = kept
            self.last_rowcount = deleted
            return []

        raise AssertionError(f"Unexpected SQL in FakePgConn: {norm}")


class TestPgArchiveRules(unittest.TestCase):
    def setUp(self):
        self.now = 1_800_000_000
        self.cutoff = self.now - 30 * 86400
        self.old = self.cutoff - 100
        self.new = self.cutoff + 100

    def test_rules_a_b_c_and_r43_digest_only(self):
        rows = [
            # (fn_a, p1): seq 1 and seq 2 both have h_a1 (old), seq 3 has h_a2 (old, newest answered).
            # Rule A protects seq 3 (newest answered for fn_a/p1); Rule B protects seq 2 (newest non-NULL h_a1)
            # and seq 3 (newest non-NULL h_a2). Candidate: seq 1.
            _make_row(1, self.old, function="fn_a", params_sha="p1", answer='{"v":1}', answer_sha="h_a1"),
            _make_row(2, self.old + 1, function="fn_a", params_sha="p1", answer='{"v":1}', answer_sha="h_a1"),
            _make_row(3, self.old + 2, function="fn_a", params_sha="p1", answer='{"v":2}', answer_sha="h_a2"),
            # (fn_b, p2): old text h_b (seq 4), newer old text h_b (seq 5) -> Rule B protects seq 5.
            # Also seq 6 is newer answered with h_b2 (so Rule A protects 6, not 5). Candidate: seq 4.
            _make_row(4, self.old, function="fn_b", params_sha="p2", answer='{"v":"b"}', answer_sha="h_b"),
            _make_row(5, self.old + 1, function="fn_b", params_sha="p2", answer='{"v":"b"}', answer_sha="h_b"),
            _make_row(6, self.old + 2, function="fn_b", params_sha="p2", answer='{"v":"b2"}', answer_sha="h_b2"),
            # Rule C: seq 7 is old non-NULL with h_c, seq 8 is old non-NULL with h_c,
            # seq 9 is NEW retained NULL row with h_c -> Rule C protects seq 8 (strictly preceding 9).
            # seq 10 is NEW non-NULL with h_c (so Rule B protects 10, NOT 8). Candidate: seq 7.
            _make_row(7, self.old, function="fn_c", params_sha="p3", answer='{"v":"c"}', answer_sha="h_c"),
            _make_row(8, self.old + 1, function="fn_c", params_sha="p3", answer='{"v":"c"}', answer_sha="h_c"),
            _make_row(9, self.new, function="fn_c", params_sha="p3", answer=None, answer_sha="h_c"),
            _make_row(10, self.new + 1, function="fn_c", params_sha="p3", answer='{"v":"c"}', answer_sha="h_c"),
            # R43 >8192B digest-only row: seq 11 is NEW answered NULL with no non-NULL anchor anywhere.
            # Rule A protects seq 11; r43_digest_only_count == 1.
            _make_row(11, self.new, function="fn_big", params_sha="p_big", answer=None, answer_sha="h_big"),
            # Old refused row (seq 12): unprotected candidate.
            _make_row(12, self.old, function="fn_r", params_sha="p_r", outcome="refused"),
        ]
        conn = FakePgConn(rows)
        plan = MOD.snapshot_plan(conn, "work", self.cutoff)

        candidate_seqs = [item[0] for item in plan["candidate_rows"]]
        # Protected in old window: 2 (Rule B), 3 (Rule A+B), 5 (Rule B), 6 (Rule A+B), 8 (Rule C).
        # Candidate old rows: 1, 4, 7, 12.
        self.assertEqual(candidate_seqs, [1, 4, 7, 12])
        self.assertEqual(plan["r43_digest_only_count"], 1)
        self.assertEqual(plan["protected_rule_c_count"], 1)
        # First query must be REPEATABLE READ READ ONLY snapshot.
        self.assertTrue(conn.queries[0].startswith("BEGIN TRANSACTION ISOLATION LEVEL REPEATABLE READ READ ONLY"))
        # Zero table or advisory locks emitted.
        for q in conn.queries:
            self.assertNotIn("LOCK TABLE", q)
            self.assertNotIn("pg_advisory_lock", q)
            self.assertNotIn("action_log", q)
            self.assertNotIn("history", q)
            self.assertNotIn("heads_t_check_run", q)

    def test_rule_c_protects_anchor_for_rule_a_retained_old_null_row(self):
        # Regression test: an old answer IS NULL row retained by Rule A (seq 2) must
        # still have its strictly preceding non-NULL anchor (seq 1) protected by Rule C,
        # even when a later row from another (function, parameters_sha256) (seq 3) is
        # protected by Rule B.
        rows = [
            _make_row(1, self.old, function="f1", params_sha="p1", answer='{"ok":true}', answer_sha="h1"),
            _make_row(2, self.old + 1, function="f1", params_sha="p1", answer=None, answer_sha="h1"),
            _make_row(3, self.old + 2, function="f2", params_sha="p2", answer='{"ok":true}', answer_sha="h1"),
        ]
        conn = FakePgConn(rows)
        plan = MOD.snapshot_plan(conn, "work", self.cutoff)
        self.assertEqual(plan["protected_rule_c_count"], 1)
        self.assertEqual(plan["retained_null_count"], 1)
        self.assertEqual([item[0] for item in plan["candidate_rows"]], [])

    def test_stalled_mvcc_writer_and_frozen_digest_delete(self):
        rows = [
            _make_row(1, self.old, function="fn_x", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
            _make_row(2, self.old + 1, function="fn_x", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
            _make_row(3, self.old + 2, function="fn_x", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
        ]
        post_writer_row = _make_row(4, self.old, function="fn_x", params_sha="p1", answer='{"v":"late"}', answer_sha="h4")
        # Row 1 mutated after snapshot -> digest mismatch must skip deletion of row 1.
        conn = FakePgConn(rows, post_snapshot_rows=[post_writer_row], mutate_before_delete={1: '{"v":"tampered"}'})
        plan = MOD.snapshot_plan(conn, "work", self.cutoff)
        self.assertEqual(plan["max_candidate_seq"], 3)
        self.assertEqual([item[0] for item in plan["candidate_rows"]], [1, 2])

        res = MOD.delete_frozen_batches(conn, "work", plan["candidate_rows"], batch_size=1)
        self.assertEqual(res["batches"], 2)
        self.assertEqual(res["deleted_count"], 1)  # only seq 2 deleted
        self.assertEqual(res["skipped_digest_mismatch"], 1)  # seq 1 skipped
        remaining = [r["seq"] for r in conn.rows]
        self.assertEqual(remaining, [1, 3, 4])

    def test_export_staging_restore_failure_aborts_with_zero_deletes(self):
        rows = [
            _make_row(1, self.old, function="fn_x", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
            _make_row(2, self.old + 1, function="fn_x", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
        ]
        with tempfile.TemporaryDirectory() as tmp:
            store_dir = Path(tmp) / "store"
            out_dir = Path(tmp) / "archive"
            store_dir.mkdir()
            _write_backend_json(store_dir, tmp)

            for flag in ("fail_staging_query", "corrupt_staging_digest", "drop_staging_row"):
                fake_conn = FakePgConn(rows, **{flag: True})
                stdout = io.StringIO()
                with (
                    mock.patch.object(MOD, "PgUnixConn", return_value=mock.MagicMock(__enter__=lambda s: fake_conn, __exit__=lambda s, *a: None)),
                    redirect_stdout(stdout),
                ):
                    rc = MOD.main([
                        "--store-dir", str(store_dir),
                        "--domain", "work",
                        "--out", str(out_dir),
                        "--prune", "--confirm",
                        "--now", str(self.now),
                    ])
                self.assertEqual(rc, 4, f"expected exit 4 for {flag}")
                summary = json.loads(stdout.getvalue().strip())
                self.assertEqual(summary["status"], "error")
                self.assertEqual(summary["deleted_count"], 0)
                self.assertEqual(len(fake_conn.rows), 2)
                self.assertFalse(any(q.startswith("DELETE FROM") for q in fake_conn.queries))

    def test_no_on_conflict_do_nothing_in_script(self):
        import ast
        tree = ast.parse(SCRIPT.read_text(encoding="utf-8"))
        # Check non-docstring string constants for any SQL ON CONFLICT DO NOTHING clause.
        docstring_nodes = set()
        for node in ast.walk(tree):
            if isinstance(node, (ast.Module, ast.ClassDef, ast.FunctionDef, ast.AsyncFunctionDef)):
                if node.body and isinstance(node.body[0], ast.Expr) and isinstance(node.body[0].value, ast.Constant):
                    docstring_nodes.add(id(node.body[0].value))
        for node in ast.walk(tree):
            if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in docstring_nodes:
                self.assertNotIn("ON CONFLICT DO NOTHING", node.value.upper())

    def test_export_and_read_round_trip(self):
        rows = [
            _make_row(10, self.old, function="fn_r", params_sha="p1", answer='{"v":10}', answer_sha="h10"),
            _make_row(11, self.old + 1, function="fn_r", params_sha="p1", answer='{"v":10}', answer_sha="h10"),
        ]
        conn = FakePgConn(rows)
        plan = MOD.snapshot_plan(conn, "work", self.cutoff)
        with tempfile.TemporaryDirectory() as tmp:
            out_dir = Path(tmp) / "archive"
            exported = MOD.export_archive(out_dir, "work", "work", 30, self.cutoff, self.now, plan)
            self.assertTrue(exported["data_path"].is_file())
            self.assertTrue(exported["sha_path"].is_file())
            self.assertTrue(exported["manifest_path"].is_file())

            # --read present -> exit 0 with compact JSON line
            out_buf = io.StringIO()
            with redirect_stdout(out_buf):
                rc = MOD.read_archived("fn_calls:10", out_dir)
            self.assertEqual(rc, 0)
            rec = json.loads(out_buf.getvalue().strip())
            self.assertEqual(rec["seq"], 10)
            self.assertEqual(rec["answer"], '{"v":10}')

            # --read absent -> exit 1 and nothing on stdout
            out_buf = io.StringIO()
            with redirect_stdout(out_buf):
                rc = MOD.read_archived("fn_calls:999", out_dir)
            self.assertEqual(rc, 1)
            self.assertEqual(out_buf.getvalue(), "")

            # Tampered sha256 fails staging restore verification
            exported["sha_path"].write_text(f"{'f'*64}  {exported['data_path'].name}\n", encoding="utf-8")
            with self.assertRaises(MOD.VerificationFailed):
                MOD.verify_staging_restore(conn, exported["data_path"], exported["sha_path"], plan["candidate_rows"])

    def test_cli_refusals(self):
        with tempfile.TemporaryDirectory() as tmp:
            store_dir = Path(tmp)
            # --prune without --confirm
            out = io.StringIO()
            with redirect_stdout(out):
                rc = MOD.main(["--store-dir", str(store_dir), "--prune"])
            self.assertEqual(rc, 2)
            self.assertEqual(json.loads(out.getvalue())["code"], "prune_requires_confirm")

            # missing backend.json
            out = io.StringIO()
            with redirect_stdout(out):
                rc = MOD.main(["--store-dir", str(store_dir), "--dry-run"])
            self.assertEqual(rc, 2)
            self.assertEqual(json.loads(out.getvalue())["code"], "backend_marker_missing")

            # sqlite backend.json
            (store_dir / "backend.json").write_text('{"backend":"sqlite"}', encoding="utf-8")
            out = io.StringIO()
            with redirect_stdout(out):
                rc = MOD.main(["--store-dir", str(store_dir), "--dry-run"])
            self.assertEqual(rc, 2)
            self.assertEqual(json.loads(out.getvalue())["code"], "backend_not_postgresql")

            # unknown domain
            _write_backend_json(store_dir, tmp, domain="work")
            out = io.StringIO()
            with redirect_stdout(out):
                rc = MOD.main(["--store-dir", str(store_dir), "--domain", "other", "--dry-run"])
            self.assertEqual(rc, 2)
            self.assertEqual(json.loads(out.getvalue())["code"], "unknown_domain")

    def test_mock_pg_unix_socket_end_to_end(self):
        now = self.now
        old = self.old
        rows = [
            _make_row(1, old, function="fn_s", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
            _make_row(2, old + 1, function="fn_s", params_sha="p1", answer='{"v":1}', answer_sha="h1"),
        ]
        fake = FakePgConn(rows)

        with tempfile.TemporaryDirectory() as tmp:
            sock_path = os.path.join(tmp, ".s.PGSQL.5432")
            srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            srv.bind(sock_path)
            srv.listen(2)

            def serve_one():
                conn, _ = srv.accept()
                try:
                    # Startup message: length + body
                    raw_len = conn.recv(4)
                    msg_len = struct.unpack("!i", raw_len)[0]
                    _ = conn.recv(msg_len - 4)
                    conn.sendall(_encode_pg_msg(b"R", struct.pack("!i", 0)))
                    conn.sendall(_encode_ready(b"I"))
                    while True:
                        head = conn.recv(5)
                        if not head:
                            break
                        tag = head[:1]
                        length = struct.unpack("!i", head[1:])[0]
                        body = b""
                        while len(body) < length - 4:
                            body += conn.recv(length - 4 - len(body))
                        if tag == b"X":
                            break
                        if tag == b"Q":
                            sql = body.rstrip(b"\0").decode("utf-8")
                            result_rows = fake.query(sql)
                            for r in result_rows:
                                conn.sendall(_encode_data_row(r))
                            cmd = f"DELETE {fake.last_rowcount}" if sql.startswith("DELETE") else "SELECT 0"
                            conn.sendall(_encode_cmd_complete(cmd))
                            conn.sendall(_encode_ready(b"T" if fake.in_tx else b"I"))
                finally:
                    conn.close()

            t = threading.Thread(target=serve_one, daemon=True)
            t.start()
            try:
                store_dir = Path(tmp) / "store"
                out_dir = Path(tmp) / "archive"
                store_dir.mkdir()
                _write_backend_json(store_dir, tmp, port=5432)

                proc = subprocess.run(
                    [
                        sys.executable, "-I", "-B", str(SCRIPT),
                        "--store-dir", str(store_dir),
                        "--domain", "work",
                        "--out", str(out_dir),
                        "--prune", "--confirm",
                        "--now", str(now),
                    ],
                    capture_output=True,
                    text=True,
                    check=False,
                )
                self.assertEqual(proc.returncode, 0, msg=proc.stderr + proc.stdout)
                summary = json.loads(proc.stdout.strip())
                self.assertEqual(summary["status"], "ok")
                self.assertEqual(summary["mode"], "pruned")
                self.assertEqual(summary["candidate_count"], 1)
                self.assertEqual(summary["exported_count"], 1)
                self.assertTrue(summary["staging_restore_verified"])
                self.assertEqual(summary["deleted_count"], 1)
                self.assertEqual(summary["extra_writer_locks"], 0)
                self.assertEqual([r["seq"] for r in fake.rows], [2])
            finally:
                t.join(timeout=2)
                srv.close()

    def test_systemd_units_hardened(self):
        svc = SERVICE.read_text(encoding="utf-8")
        tmr = TIMER.read_text(encoding="utf-8")
        self.assertIn("ConditionPathExists=/var/lib/ontology-platform/ont/v2/backend.json", svc)
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        for directive in (
            "Type=oneshot",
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
        ):
            self.assertIn(directive, svc)
        self.assertIn("OnCalendar=", tmr)
        self.assertIn("Persistent=true", tmr)


if __name__ == "__main__":
    unittest.main()
