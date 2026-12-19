#!/usr/bin/env python3
"""Offline tests of the store's retention: scripts/ap-store-archive (fn_calls 7 days, history, action_log and
action_edits 30 days, verified archive before any delete, batches of at most 500 rows, --vacuum, --read, the
encrypted off-host copy), deploy/ap-store-archive.{service,timer}, and the archive read-back of
scripts/restore-drill.sh. Scratch stores built from engine/crates/ont-sql/schema.sql, fakes of rclone, gpg,
gcloud and ont on PATH; never this host's store, remote or archive directory.
"""
import contextlib
import gzip
import hashlib
import importlib.machinery
import importlib.util
import io
import json
import os
import shutil
import sqlite3
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path
from unittest import mock

REPO_ROOT = Path(__file__).resolve().parent.parent
ARCHIVE_BIN = REPO_ROOT / "scripts" / "ap-store-archive"
DRILL_SCRIPT = REPO_ROOT / "scripts" / "restore-drill.sh"
SERVICE = REPO_ROOT / "deploy" / "ap-store-archive.service"
TIMER = REPO_ROOT / "deploy" / "ap-store-archive.timer"
ONT_SCHEMA_SQL = REPO_ROOT / "engine" / "crates" / "ont-sql" / "schema.sql"

NOW = 1_765_000_000
DAY = 86_400
TABLES = ("history", "action_log", "action_edits", "fn_calls")
DIGEST = {c: c * 64 for c in "abcdef"}


def write_exec(path: Path, content: str) -> None:
    path.write_text(content, encoding="utf-8")
    path.chmod(0o755)


def load_tool():
    """The tool as a module, for the tests that change one of its steps in process."""
    sys.dont_write_bytecode = True
    loader = importlib.machinery.SourceFileLoader("ap_store_archive", str(ARCHIVE_BIN))
    spec = importlib.util.spec_from_loader("ap_store_archive", loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def history(con, seq, key, age_days, ingested=None):
    at = NOW - age_days * DAY if ingested is None else ingested
    con.execute(
        """
        INSERT INTO history(sequence, type, key, revision, source_revision, observed_at, fresh_until, change,
                            supersedes, coverage, fields, lineage, ingested_at, schema_version)
        VALUES (?, 'item', ?, ?, 's', ?, ?, 'initial', NULL, 'complete', '{"n":{"value":1}}', '{}', ?, 1)
        """,
        (seq, key, f"r{seq}", at, at + DAY, at),
    )


def action(con, seq, age_days, edits):
    con.execute(
        """
        INSERT INTO action_log(seq, action_id, action_type, domain, schema_domain, schema_version, actor,
                               submitted_at, parameters, basis, edits, outcome, code, failed, request_id,
                               elapsed_ms, functions)
        VALUES (?, ?, 'create_item', 'work', 'work', 1, '{}', ?, '{}', '{}', '[]', 'applied', NULL, NULL, NULL, 4, '[]')
        """,
        (seq, f"act-{seq}", NOW - age_days * DAY),
    )
    for ordinal, hseq in enumerate(edits):
        con.execute("INSERT INTO action_edits(action_seq, ordinal, history_sequence) VALUES (?, ?, ?)", (seq, ordinal, hseq))


def fn_call(con, seq, age_days, digest, answer, refused=False):
    con.execute(
        """
        INSERT INTO fn_calls(seq, function, kind, schema_version, schema_sha256, text_sha256, actor, called_at,
                             parameters_sha256, outcome, code, answer, answer_sha256, elapsed_ms, action_seq)
        VALUES (?, 'sql_work_brief', 'sql', 1, ?, ?, '{"agent":"test"}', ?, ?, ?, ?, ?, ?, 3, NULL)
        """,
        (
            seq,
            "0" * 64,
            "1" * 64,
            int(NOW - age_days * DAY),
            "2" * 64,
            "refused" if refused else "answered",
            "unknown_function" if refused else None,
            None if refused else answer,
            None if refused else digest,
        ),
    )


def make_store(path: Path, fn_rows=()) -> None:
    """history 1 (40 days, superseded), 2 (40 days, a head's), 3 (10 days, a head's); action 1 (40 days) edited
    1 and 2, action 2 (10 days) edited 3; then the fn_calls rows given as (seq, age_days, digest, answer[, refused])."""
    con = sqlite3.connect(str(path))
    try:
        con.executescript(ONT_SCHEMA_SQL.read_text(encoding="utf-8"))
        con.execute("PRAGMA journal_mode = WAL")
        con.execute("PRAGMA foreign_keys = ON")
        con.execute(
            "INSERT INTO schema_installs(version, sha256, bytes, installed_at) VALUES (1, ?, ?, ?)",
            ("0" * 64, b"{}", NOW - 200 * DAY),
        )
        history(con, 1, "obj-a", 40)
        history(con, 2, "obj-b", 40)
        history(con, 3, "obj-a", 10)
        con.execute(
            "INSERT INTO heads(type, key, fields, revision, sequence, scope, retracted) "
            "VALUES ('item', 'obj-a', '{}', 'r3', 3, '{}', 0), ('item', 'obj-b', '{}', 'r2', 2, '{}', 0)"
        )
        action(con, 1, 40, [1, 2])
        action(con, 2, 10, [3])
        for row in fn_rows:
            fn_call(con, *row)
        con.commit()
    finally:
        con.close()


def table_rows(db: Path) -> dict:
    con = sqlite3.connect(str(db))
    try:
        return {
            t: con.execute(f"SELECT * FROM {t} ORDER BY 1, 2").fetchall()
            for t in ("heads", "history", "action_log", "action_edits", "fn_calls")
        }
    finally:
        con.close()


def seqs(db: Path, table: str, col: str) -> list[int]:
    con = sqlite3.connect(str(db))
    try:
        return [r[0] for r in con.execute(f"SELECT {col} FROM {table} ORDER BY {col}")]
    finally:
        con.close()


def fk_check(db: Path) -> list:
    con = sqlite3.connect(str(db))
    try:
        return con.execute("PRAGMA foreign_key_check").fetchall()
    finally:
        con.close()


class Base(unittest.TestCase):
    def setUp(self):
        self._tmp = tempfile.TemporaryDirectory(prefix="test-store-archive-")
        self.addCleanup(self._tmp.cleanup)
        self.tmp = Path(self._tmp.name)
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        self.remote = self.tmp / "remote"
        self.poison = self.tmp / "ont-called"
        # An ont that must never run: the tool writes no store through ont and reads none.
        write_exec(self.bin / "ont", f"#!/bin/sh\necho called > '{self.poison}'\nexit 99\n")
        # rclone over a directory: <name>:<path> is <remote>/<name>/<path>; a decoy secret on stderr.
        write_exec(
            self.bin / "rclone",
            """#!/usr/bin/env bash
set -euo pipefail
echo "DECOY_RCLONE_SECRET" >&2
echo "rclone $*" >> "$TEST_REMOTE/calls.log"
dir() { printf '%s/%s/%s' "$TEST_REMOTE" "${1%%:*}" "${1#*:}"; }
case "$1" in
  lsf)  # lsf [--format X] [--hash X] [--files-only] <dest>: one line md5;size;name a file
    shift; dest=""; fmt=""
    while [ $# -gt 0 ]; do case "$1" in --format) fmt=$2; shift 2 ;; --hash|--include) shift 2 ;; --*) shift ;; *) dest=$1; shift ;; esac; done
    d=$(dir "$dest"); [ -d "$d" ] || exit 3; [ -z "${FAKE_RCLONE_FAIL_LSF:-}" ] || exit 1
    for f in "$d"/*; do
      [ -f "$f" ] || continue
      [ -n "$fmt" ] || { basename "$f"; continue; }
      h=$(md5sum < "$f" | cut -d' ' -f1); [ -z "${FAKE_RCLONE_EMPTY_HASH:-}" ] || h=""
      printf '%s;%s;%s\\n' "$h" "$(stat -c %s "$f")" "$(basename "$f")"
    done ;;
  copyto)
    [ -z "${FAKE_RCLONE_FAIL_COPY:-}" ] || exit 1
    if [[ "$2" == /* ]]; then
      [ -z "${FAKE_RCLONE_DROP_COPY:-}" ] || exit 0   # reports success, copies nothing
      t=$(dir "$3"); mkdir -p "$(dirname "$t")"; cp "$2" "$t"
      case "${FAKE_RCLONE_TAMPER:-}" in
        size) printf 'x' >> "$t" ;;
        md5) printf 'Z' | dd of="$t" bs=1 count=1 conv=notrunc 2> /dev/null ;;
      esac
    else cp "$(dir "$2")" "$3"; fi ;;
  *) exit 9 ;;
esac
""",
        )
        # gpg: --encrypt writes a marker and the plain bytes; --decrypt strips the marker; --import reads stdin.
        write_exec(
            self.bin / "gpg",
            """#!/usr/bin/env bash
out=""; dec=""; enc=0; imp=0; last=""
while [ $# -gt 0 ]; do
  case "$1" in
    --output) out=$2; shift 2 ;;
    --decrypt) dec=$2; shift 2 ;;
    --encrypt) enc=1; shift ;;
    --import) imp=1; shift ;;
    *) last=$1; shift ;;
  esac
done
echo "DECOY_GPG_NOISE" >&2
[ -z "${FAKE_GPG_FAIL:-}" ] || exit 2
if [ "$imp" = 1 ]; then cat > /dev/null; exit 0; fi
if [ "$enc" = 1 ]; then { printf 'FAKEPGP\\n'; cat -- "$last"; } > "$out"; exit 0; fi
if [ -n "$dec" ]; then tail -c +9 -- "$dec" > "$out"; exit 0; fi
exit 0
""",
        )
        write_exec(self.bin / "gpgconf", "#!/bin/sh\nexit 0\n")
        write_exec(self.bin / "gcloud", "#!/bin/sh\necho DECOY_GCLOUD_TOKEN >&2\necho fake-key-material\n")
        self.env = dict(os.environ)
        self.env["PATH"] = f"{self.bin}:{self.env.get('PATH', '')}"
        self.env["TEST_REMOTE"] = str(self.remote)
        self.remote.mkdir()
        self.addCleanup(lambda: self.assertFalse(self.poison.exists(), "ont was invoked"))
        # The settings every pruning run of these tests passes: a remote on the fake rclone and a recipient file.
        recipient = self.tmp / "default-recipient.asc"
        recipient.write_text("PUBLIC KEY\n", encoding="utf-8")
        self.cfg = self.tmp / "default-backup.json"
        self.cfg.write_text(json.dumps({"remote": "r:enc", "recipient": str(recipient)}), encoding="utf-8")
        self.dest = self.remote / "r" / "enc" / "store-archive"

    def with_config(self, args) -> list:
        """The arguments of a pruning run get the fake backup settings unless they carry their own."""
        args = list(args)
        if "--prune" in args and "--confirm" in args and "--backup-config" not in args:
            args += ["--backup-config", str(self.cfg)]
        return args

    def run_tool(self, *args, extra_env=None) -> subprocess.CompletedProcess:
        env = dict(self.env)
        env.update(extra_env or {})
        return subprocess.run(
            [sys.executable, "-I", "-B", str(ARCHIVE_BIN), *args],
            capture_output=True,
            text=True,
            env=env,
            check=False,
        )

    def archive(self, db: Path, out: Path, *extra, now=NOW) -> tuple[int, dict]:
        proc = self.run_tool("--store", str(db), "--out", str(out), "--now", str(now), *self.with_config(extra))
        self.assertNotIn("DECOY", proc.stdout + proc.stderr)
        lines = proc.stdout.splitlines()
        self.assertEqual(len(lines), 1, proc.stdout + proc.stderr)
        return proc.returncode, json.loads(lines[0])

    def in_process(self, argv: list[str], tool=None, **patches) -> tuple[int, dict]:
        tool = tool or load_tool()
        out = io.StringIO()
        argv = self.with_config(argv)
        with contextlib.ExitStack() as stack:
            stack.enter_context(mock.patch.dict(os.environ, {"PATH": self.env["PATH"], "TEST_REMOTE": str(self.remote)}))
            for name, value in patches.items():
                stack.enter_context(mock.patch.object(tool, name, value))
            stack.enter_context(contextlib.redirect_stdout(out))
            code = tool.main(argv)
        return code, json.loads(out.getvalue().strip())


class ArchiveTests(Base):
    def test_fn_calls_older_than_seven_days_move_and_read_back(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}'), (2, 8, None, None, True), (3, 3, DIGEST["b"], '{"n":2}')])
        before = table_rows(db)

        code, res = self.archive(db, out, "--prune", "--confirm")
        self.assertEqual(code, 0, res)
        self.assertEqual(res["status"], "ok")
        self.assertEqual(res["mode"], "pruned")
        self.assertEqual((res["fn_calls_days"], res["log_days"]), (7, 30))
        self.assertTrue(res["checksum_verified"])
        self.assertFalse(res["vacuumed"])
        self.assertEqual(res["exported_counts"], {"history": 1, "action_log": 1, "action_edits": 2, "fn_calls": 2})
        self.assertEqual(res["pruned_counts"], res["exported_counts"])
        self.assertEqual(res["foreign_key_check"], [])
        self.assertEqual((res["heads_count_before"], res["heads_count_after"]), (2, 2))

        # The store keeps the fn_calls row of 3 days, the heads' history rows and the action of 10 days.
        self.assertEqual(seqs(db, "fn_calls", "seq"), [3])
        self.assertEqual(seqs(db, "history", "sequence"), [2, 3])
        self.assertEqual(seqs(db, "action_log", "seq"), [2])
        self.assertEqual(fk_check(db), [])

        # Each file is in both manifests with its row count; the .sha256 lines match the bytes.
        manifest = json.loads(Path(res["files"]["manifest"]).read_text(encoding="utf-8"))
        self.assertEqual(manifest["exported_counts"], res["exported_counts"])
        fn_file = Path(res["files"]["fn_calls"])
        self.assertTrue(fn_file.name.endswith(".fn_calls.jsonl.gz"))
        sha_lines = Path(res["files"]["sha256"]).read_text(encoding="utf-8").splitlines()
        self.assertEqual(len(sha_lines), 4)
        for line in sha_lines:
            digest, name = line.split("  ", 1)
            self.assertEqual(hashlib.sha256((out / name).read_bytes()).hexdigest(), digest)
            self.assertEqual(manifest["sha256"][name], digest)
        self.assertIn(fn_file.name, [line.split("  ", 1)[1] for line in sha_lines])

        # One archived row of each table, read back by its key, is the row the store held.
        cols = ["seq", "function", "kind", "schema_version", "schema_sha256", "text_sha256", "actor", "called_at",
                "parameters_sha256", "outcome", "code", "answer", "answer_sha256", "elapsed_ms", "action_seq"]
        read = self.run_tool("--read", "fn_calls:1", "--out", str(out))
        self.assertEqual(read.returncode, 0, read.stderr)
        self.assertEqual(len(read.stdout.splitlines()), 1)
        self.assertEqual(json.loads(read.stdout), dict(zip(cols, before["fn_calls"][0])))
        refused = self.run_tool("--read", "fn_calls:2", "--out", str(out))
        self.assertEqual(json.loads(refused.stdout)["outcome"], "refused")
        for spec, field, value in (("history:1", "sequence", 1), ("action_log:1", "seq", 1),
                                   ("action_edits:1:1", "history_sequence", 2)):
            got = self.run_tool("--read", spec, "--out", str(out))
            self.assertEqual(got.returncode, 0, spec)
            self.assertEqual(json.loads(got.stdout)[field], value, spec)

        # Absent: exit 1 and nothing on stdout; a malformed key is refused.
        for spec in ("fn_calls:3", "history:2", "action_edits:2:0"):
            absent = self.run_tool("--read", spec, "--out", str(out))
            self.assertEqual((absent.returncode, absent.stdout), (1, ""), spec)
        bad = self.run_tool("--read", "action_edits:1", "--out", str(out))
        self.assertEqual((bad.returncode, bad.stdout), (2, ""))

        # A second run the same second writes a new stem and never overwrites the first run's files.
        first = {p.name: p.read_bytes() for p in out.iterdir() if p.is_file() and not p.name.startswith(".")}
        code, again = self.archive(db, out, "--prune", "--confirm")
        self.assertEqual(code, 0, again)
        self.assertEqual(again["exported_counts"], {t: 0 for t in TABLES})
        for name, data in first.items():
            self.assertEqual((out / name).read_bytes(), data, name)
        self.assertEqual(self.run_tool("--read", "fn_calls:1", "--out", str(out)).stdout, read.stdout)

    def test_a_kept_null_answer_still_resolves_its_text(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        a, b, c, d, e = (DIGEST[k] for k in "abcde")
        rows = [
            (10, 20, a, '{"t":"a"}'), (11, 15, a, '{"t":"a"}'), (12, 2, a, None),   # a: 11 stays, 10 goes
            (13, 20, b, '{"t":"b"}'), (14, 12, b, None),                            # b: no kept NULL row, both go
            (15, 10, c, '{"t":"c"}'), (16, 2, c, None), (17, 1, c, '{"t":"c"}'),    # c: 16 repeats 15, 15 stays
            (18, 2, d, None),                                                        # d: over 8,192 bytes, no text row
            (19, 9, e, '{"t":"e"}'), (20, 8, e, '{"t":"e"}'), (21, 1, e, None), (22, 0.5, e, None),  # e: 20 stays
        ]
        make_store(db, rows)

        code, res = self.archive(db, out, "--prune", "--confirm")
        self.assertEqual(code, 0, res)
        self.assertEqual(seqs(db, "fn_calls", "seq"), [11, 12, 15, 16, 17, 18, 20, 21, 22])
        self.assertEqual(res["kept_counts"]["fn_calls_text_of_kept_rows"], 3)
        self.assertEqual(res["pruned_counts"]["fn_calls"], 4)

        # Every kept answered row with answer NULL resolves its text: the newest earlier row of its digest whose
        # answer is not NULL is in the store (the digest d never had one: an answer over 8,192 bytes).
        con = sqlite3.connect(str(db))
        try:
            nulls = con.execute(
                "SELECT seq, answer_sha256 FROM fn_calls WHERE outcome = 'answered' AND answer IS NULL"
            ).fetchall()
            for seq, digest in nulls:
                if digest == d:
                    continue
                text = con.execute(
                    "SELECT answer FROM fn_calls WHERE answer_sha256 = ? AND answer IS NOT NULL AND seq < ? "
                    "ORDER BY seq DESC LIMIT 1",
                    (digest, seq),
                ).fetchone()
                self.assertIsNotNone(text, seq)
            # And the history row each head references stays: the 40-day row of obj-b with the 10-day one.
            self.assertEqual(
                con.execute("SELECT COUNT(*) FROM heads WHERE sequence NOT IN (SELECT sequence FROM history)").fetchone()[0],
                0,
            )
        finally:
            con.close()
        self.assertEqual(seqs(db, "history", "sequence"), [2, 3])
        self.assertEqual(fk_check(db), [])

        # The rows that went are in the archive, the protected ones are not.
        with gzip.open(res["files"]["fn_calls"], "rt", encoding="utf-8") as gz:
            self.assertEqual([json.loads(line)["seq"] for line in gz], [10, 13, 14, 19])

    def test_a_null_answer_written_during_the_run_keeps_its_text(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        b = DIGEST["b"]
        make_store(db, [(13, 20, b, '{"t":"b"}'), (14, 12, b, None)])
        tool = load_tool()
        verify = tool.verify_archive

        def verify_then_write(*args, **kwargs):
            got = verify(*args, **kwargs)
            con = sqlite3.connect(str(db))
            fn_call(con, 30, 0, b, None)  # an engine call that repeats b after the snapshot
            con.commit()
            con.close()
            return got

        code, res = self.in_process(
            ["--store", str(db), "--out", str(out), "--now", str(NOW), "--prune", "--confirm"],
            tool=tool,
            verify_archive=verify_then_write,
        )
        self.assertEqual(code, 0, res)
        self.assertEqual(seqs(db, "fn_calls", "seq"), [13, 30])
        self.assertEqual(res["kept_counts"]["fn_calls_written_after_snapshot"], 1)

    def test_failed_verification_deletes_nothing(self):
        def truncate(out: Path, name: str):
            data = (out / name).read_bytes()
            (out / name).write_bytes(data[: len(data) // 2])

        def wrong_digest(out: Path, name: str):
            sha = next(out.glob("*.sha256"))
            sha.write_text(sha.read_text(encoding="utf-8").replace(
                sha.read_text(encoding="utf-8").split("  ")[0], "0" * 64, 1), encoding="utf-8")

        def drop_a_line(out: Path, name: str):
            with gzip.open(out / name, "rt", encoding="utf-8") as gz:
                lines = gz.readlines()
            with gzip.open(out / name, "wt", encoding="utf-8") as gz:
                gz.writelines(lines[1:])
            sha = next(out.glob("*.sha256"))
            fixed = [
                f"{hashlib.sha256((out / n).read_bytes()).hexdigest()}  {n}"
                for n in (line.split("  ", 1)[1] for line in sha.read_text(encoding="utf-8").splitlines())
            ]
            sha.write_text("\n".join(fixed) + "\n", encoding="utf-8")

        for label, corrupt in (("truncated", truncate), ("digest", wrong_digest), ("line_count", drop_a_line)):
            with self.subTest(label):
                db, out = self.tmp / f"{label}.sqlite", self.tmp / f"archive-{label}"
                make_store(db, [(1, 10, DIGEST["a"], '{"n":1}'), (2, 9, DIGEST["a"], '{"n":1}')])
                before = table_rows(db)
                tool = load_tool()
                verify = tool.verify_archive

                def corrupt_then_verify(out_dir, sha_path, expected, _c=corrupt):
                    name = next(n for n in expected if n.endswith(".fn_calls.jsonl.gz"))
                    _c(out_dir, name)
                    return verify(out_dir, sha_path, expected)

                code, res = self.in_process(
                    ["--store", str(db), "--out", str(out), "--now", str(NOW), "--prune", "--confirm"],
                    tool=tool,
                    verify_archive=corrupt_then_verify,
                )
                self.assertEqual(code, 4, res)
                self.assertEqual((res["status"], res["code"]), ("error", "verification_failed"))
                self.assertFalse(res["checksum_verified"])
                self.assertEqual(res["pruned_counts"], {t: 0 for t in TABLES})
                self.assertEqual(table_rows(db), before)
                self.assertFalse(list(out.glob("*.manifest.json")))

    def test_deletes_go_in_batches_of_at_most_500_without_vacuum(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(i, 10, DIGEST["a"], f'{{"n":{i}}}') for i in range(1, 1204)])
        tool = load_tool()
        statements: list[str] = []
        open_writer = tool.open_writer

        busy_timeouts: list[int] = []

        def traced(path):
            con = open_writer(path)
            busy_timeouts.append(con.execute("PRAGMA busy_timeout").fetchone()[0])
            con.set_trace_callback(statements.append)
            return con

        code, res = self.in_process(
            ["--store", str(db), "--out", str(out), "--now", str(NOW), "--prune", "--confirm"],
            tool=tool,
            open_writer=traced,
        )
        self.assertEqual(code, 0, res)
        self.assertEqual(res["pruned_counts"]["fn_calls"], 1203)
        self.assertLessEqual(res["largest_batch"], 500)
        # fn_calls 3 transactions (500, 500, 203), action_edits, action_log and history one each.
        self.assertEqual(res["transactions"], 6)
        self.assertEqual(statements.count("BEGIN IMMEDIATE"), 6)
        self.assertEqual(statements.count("COMMIT"), 6)
        self.assertFalse(any("VACUUM" in s.upper() or "wal_checkpoint" in s for s in statements))
        self.assertFalse(res["vacuumed"])
        self.assertEqual(seqs(db, "fn_calls", "seq"), [])
        self.assertEqual(busy_timeouts, [5000])
        self.assertEqual(tool.BUSY_TIMEOUT_MS, 5000)
        self.assertEqual(tool.BATCH_SIZE, 500)

    def test_a_busy_store_stops_the_prune_and_keeps_the_rows(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        before = table_rows(db)
        holder = sqlite3.connect(str(db), isolation_level=None)
        holder.execute("BEGIN IMMEDIATE")
        try:
            code, res = self.in_process(
                ["--store", str(db), "--out", str(out), "--now", str(NOW), "--prune", "--confirm"],
                BUSY_TIMEOUT_MS=100,
                BATCH_ATTEMPTS=2,
                BATCH_PAUSE_S=0.001,
            )
        finally:
            holder.execute("ROLLBACK")
            holder.close()
        self.assertEqual(code, 5, res)
        self.assertEqual((res["status"], res["code"]), ("failed", "store_busy"))
        self.assertEqual(res["busy_waits"], 2)
        self.assertTrue(res["checksum_verified"])
        self.assertEqual(table_rows(db), before)
        # The next run archives the same rows again and deletes them.
        code, res = self.archive(db, out, "--prune", "--confirm", now=NOW + 60)
        self.assertEqual(code, 0, res)
        self.assertEqual(seqs(db, "fn_calls", "seq"), [])

    def test_vacuum_only_with_its_flag_and_older_than_days_sets_the_log_window(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        code, res = self.archive(db, out, "--vacuum")
        self.assertEqual((code, res["code"]), (2, "vacuum_requires_prune"))
        code, res = self.archive(db, out, "--prune")
        self.assertEqual((code, res["code"]), (2, "prune_requires_confirm"))
        self.assertEqual(len(table_rows(db)["fn_calls"]), 1)

        # --older-than-days stays accepted: the 30-day window becomes 90, fn_calls keeps 7.
        code, res = self.archive(db, out, "--older-than-days", "90", "--prune", "--confirm", "--vacuum")
        self.assertEqual(code, 0, res)
        self.assertEqual((res["log_days"], res["older_than_days"], res["fn_calls_days"]), (90, 90, 7))
        self.assertEqual(res["exported_counts"], {"history": 0, "action_log": 0, "action_edits": 0, "fn_calls": 1})
        self.assertTrue(res["vacuumed"])
        self.assertEqual(seqs(db, "history", "sequence"), [1, 2, 3])
        code, res = self.archive(db, out, "--fn-calls-days", "0")
        self.assertEqual((code, res["code"]), (2, "invalid_fn_calls_days"))

    def test_off_host_copy_encrypts_every_new_file(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        recipient = self.tmp / "recipient.asc"
        recipient.write_text("PUBLIC KEY\n", encoding="utf-8")
        cfg = self.tmp / "backup.json"
        cfg.write_text(json.dumps({"remote": "r:enc", "recipient": str(recipient)}), encoding="utf-8")
        dest = self.remote / "r" / "enc" / "store-archive"

        code, res = self.archive(db, out, "--prune", "--confirm", "--backup-config", str(cfg))
        self.assertEqual(code, 0, res)
        self.assertEqual(res["off_host"], {"remote": "copied", "code": None, "copied": 6})
        local = sorted(p.name for p in out.iterdir() if p.is_file() and not p.name.startswith("."))
        self.assertEqual(sorted(p.name for p in dest.iterdir()), [f"{n}.gpg" for n in local])
        for name in local:
            self.assertEqual((dest / f"{name}.gpg").read_bytes(), b"FAKEPGP\n" + (out / name).read_bytes())
        self.assertFalse(list(out.glob(".enc.*")))

        # Each run copies and verifies its own files (and earlier ones the remote lacks); one without a recipient exits 3.
        code, res = self.archive(db, out, "--prune", "--confirm", "--backup-config", str(cfg), now=NOW + DAY)
        self.assertEqual((code, res["off_host"]["copied"]), (0, 6))
        cfg.write_text(json.dumps({"remote": "r:enc"}), encoding="utf-8")
        code, res = self.archive(db, out, "--backup-config", str(cfg), now=NOW + 2 * DAY)
        self.assertEqual((code, res["code"]), (3, "recipient_missing"))
        cfg.write_text(json.dumps({"remote": "r:enc", "recipient": str(recipient)}), encoding="utf-8")
        code, res = self.archive(
            db, out, "--backup-config", str(cfg), now=NOW + 3 * DAY
        )
        self.assertEqual((code, res["off_host"]["copied"]), (0, 12))
        proc = self.run_tool("--store", str(db), "--out", str(out), "--backup-config", str(cfg),
                             extra_env={"FAKE_RCLONE_FAIL_COPY": "1"})
        self.assertEqual(proc.returncode, 3)
        self.assertEqual(json.loads(proc.stdout)["code"], "remote_copy_failed")
        self.assertNotIn("DECOY", proc.stdout + proc.stderr)

        # Settings that are not valid refuse before anything is written; no remote copies nothing.
        cfg.write_text(json.dumps({"remote": "bad remote"}), encoding="utf-8")
        fresh = self.tmp / "fresh"
        code, res = self.archive(db, fresh, "--backup-config", str(cfg))
        self.assertEqual((code, res["code"]), (2, "settings_invalid"))
        self.assertFalse(fresh.exists())
        cfg.write_text("{}", encoding="utf-8")
        code, res = self.archive(db, fresh, "--backup-config", str(cfg))
        self.assertEqual((code, res["off_host"]["remote"]), (0, "none"))

    # --- the off-host copy and its verification come before the prune; a cut prune resumes from its marker

    def prune_run(self, db: Path, out: Path, extra_env=None, now=NOW) -> tuple[int, dict]:
        proc = self.run_tool("--store", str(db), "--out", str(out), "--now", str(now),
                             *self.with_config(["--prune", "--confirm"]), extra_env=extra_env)
        self.assertNotIn("DECOY", proc.stdout + proc.stderr)
        self.assertEqual(len(proc.stdout.splitlines()), 1, proc.stdout + proc.stderr)
        return proc.returncode, json.loads(proc.stdout)

    def archive_files(self, out: Path) -> list[str]:
        return sorted(p.name for p in out.iterdir() if p.is_file() and not p.name.startswith(".") and p.name != "prune-pending.json")

    def assert_nothing_pruned(self, db, out, before, code, res, want_code):
        self.assertEqual((code, res["status"], res["code"]), (3, "failed", want_code), res)
        self.assertEqual(res["pruned_counts"], {t: 0 for t in TABLES})
        self.assertNotEqual(res["mode"], "pruned")
        self.assertEqual(table_rows(db), before)
        self.assertFalse((out / "prune-pending.json").exists())
        self.assertFalse(list(out.glob(".enc.*")))
        self.assertEqual(len([n for n in self.archive_files(out) if n.endswith(".jsonl.gz")]), 4)  # files stay

    def test_a_failed_copy_prunes_nothing(self):
        for label, env, want in (
            ("copy", {"FAKE_RCLONE_FAIL_COPY": "1"}, "remote_copy_failed"),
            ("encrypt", {"FAKE_GPG_FAIL": "1"}, "encrypt_failed"),
            ("listing", {"FAKE_RCLONE_FAIL_LSF": "1"}, "remote_list_failed"),
        ):
            with self.subTest(label):
                db, out = self.tmp / f"{label}.sqlite", self.tmp / f"archive-{label}"
                make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
                before = table_rows(db)
                code, res = self.prune_run(db, out, env)
                self.assert_nothing_pruned(db, out, before, code, res, want)
                # The next run, the remote answering, copies, verifies and prunes the same rows.
                code, res = self.prune_run(db, out, now=NOW + 60)
                self.assertEqual((code, res["off_host"]["code"]), (0, None), res)
                self.assertEqual(seqs(db, "fn_calls", "seq"), [])
                self.assertFalse((out / "prune-pending.json").exists())

    def test_a_copy_with_a_wrong_size_or_md5_prunes_nothing(self):
        for label, env in (
            ("size", {"FAKE_RCLONE_TAMPER": "size"}),
            ("md5", {"FAKE_RCLONE_TAMPER": "md5"}),
            ("empty_hash", {"FAKE_RCLONE_EMPTY_HASH": "1"}),
            ("missing_name", {"FAKE_RCLONE_DROP_COPY": "1"}),
        ):
            with self.subTest(label):
                db, out = self.tmp / f"{label}.sqlite", self.tmp / f"archive-{label}"
                make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
                before = table_rows(db)
                code, res = self.prune_run(db, out, env)
                self.assert_nothing_pruned(db, out, before, code, res, "remote_verify_failed")

        # Verified means size and MD5 of the encrypted file, as one listing shows them.
        db, out = self.tmp / "ok.sqlite", self.tmp / "archive-ok"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        code, res = self.prune_run(db, out)
        self.assertEqual((code, res["off_host"]), (0, {"remote": "copied", "code": None, "copied": 6}), res)
        self.assertIn("rclone lsf --format hsp --hash MD5 --files-only", (self.remote / "calls.log").read_text())
        self.assertEqual(seqs(db, "fn_calls", "seq"), [])
        self.assertFalse((out / "prune-pending.json").exists())

    def cut_prune(self, db: Path, out: Path, after_transactions: int = 1) -> dict:
        """A prune that stops after its first transaction (the busy store of a later batch), the rest left to the marker."""
        tool = load_tool()

        class Cut(tool.Pruner):
            def batch(self, rows, work):
                if self.transactions >= after_transactions:
                    raise tool.PruneStopped("store_busy", "cut between two transactions")
                return super().batch(rows, work)

        code, res = self.in_process(
            ["--store", str(db), "--out", str(out), "--now", str(NOW), "--prune", "--confirm"], tool=tool, Pruner=Cut
        )
        self.assertEqual((code, res["code"], res["transactions"]), (5, "store_busy", after_transactions), res)
        return res

    def test_a_prune_cut_between_transactions_resumes_from_its_marker(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        a = DIGEST["a"]
        make_store(db, [(1, 10, a, '{"n":1}'), (2, 9, DIGEST["b"], '{"n":2}')])
        res = self.cut_prune(db, out)
        # action_edits went in the one transaction; the rest stays, and the marker holds it.
        self.assertEqual(res["pruned_counts"], {"history": 0, "action_log": 0, "action_edits": 2, "fn_calls": 0})
        self.assertEqual((seqs(db, "history", "sequence"), seqs(db, "action_log", "seq")), ([1, 2, 3], [1, 2]))
        marker_path = out / "prune-pending.json"
        text = marker_path.read_text(encoding="utf-8")
        self.assertNotIn("DECOY", text)
        marker = json.loads(text)
        stem = Path(res["files"]["manifest"]).name[: -len(".manifest.json")]
        self.assertEqual(marker["stem"], stem)
        self.assertEqual(marker["keys"]["fn_calls"], [[1], [2]])
        self.assertEqual(marker["keys"]["history"], [[1]])
        self.assertEqual(sorted(e["name"] for e in marker["remote"]), [f"{n}.gpg" for n in self.archive_files(out)])
        for e in marker["remote"]:
            data = (self.dest / e["name"]).read_bytes()
            self.assertEqual((e["size"], e["md5"]), (len(data), hashlib.md5(data).hexdigest()), e["name"])
        self.assertFalse(list(out.glob(".prune-pending.json.*")))

        # An engine call that repeats the text of row 1 arrives before the next run: the kept rules still hold.
        con = sqlite3.connect(str(db))
        fn_call(con, 30, 0, a, None)
        con.commit()
        con.close()

        code, res = self.prune_run(db, out, now=NOW + 60)
        self.assertEqual(code, 0, res)
        self.assertEqual(
            res["resumed"],
            {"stem": stem, "pruned_counts": {"history": 1, "action_log": 1, "action_edits": 0, "fn_calls": 1}},
        )
        self.assertFalse(marker_path.exists())
        self.assertEqual(seqs(db, "history", "sequence"), [2, 3])
        self.assertEqual(seqs(db, "action_log", "seq"), [2])
        self.assertEqual(seqs(db, "fn_calls", "seq"), [1, 30])  # row 2 went; row 1 is the text row row 30 resolves
        self.assertEqual(fk_check(db), [])
        # The run after the resume ran as usual: its own archive is copied and verified.
        self.assertEqual(res["off_host"]["code"], None)
        self.assertNotEqual(res["files"]["manifest"], str(out / f"{stem}.manifest.json"))
        # A clean run has nothing to resume.
        code, res = self.prune_run(db, out, now=NOW + 120)
        self.assertEqual((code, res["resumed"]), (0, None))

    def test_a_marker_that_the_remote_contradicts_or_that_cannot_be_read_deletes_nothing(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        self.cut_prune(db, out)
        before = table_rows(db)
        marker_path = out / "prune-pending.json"
        marker_text = marker_path.read_text(encoding="utf-8")
        victim = next(self.dest.glob("*.fn_calls.jsonl.gz.gpg"))
        original = victim.read_bytes()

        for label, change in (
            ("md5", lambda: victim.write_bytes(b"Z" + original[1:])),
            ("size", lambda: victim.write_bytes(original + b"x")),
            ("missing", lambda: victim.unlink()),
        ):
            with self.subTest(label):
                change()
                code, res = self.prune_run(db, out, now=NOW + 60)
                self.assertEqual((code, res["code"]), (3, "remote_verify_failed"), res)
                self.assertEqual(table_rows(db), before)
                self.assertEqual(marker_path.read_text(encoding="utf-8"), marker_text)
                victim.write_bytes(original)

        for label, bad in (("garbage", "not json"), ("wrong_shape", '{"version":1,"stem":"x"}'), ("empty", "")):
            with self.subTest(label):
                marker_path.write_text(bad, encoding="utf-8")
                code, res = self.prune_run(db, out, now=NOW + 60)
                self.assertEqual((code, res["status"], res["code"]), (4, "error", "marker_invalid"), res)
                self.assertEqual(table_rows(db), before)
                self.assertEqual(marker_path.read_text(encoding="utf-8"), bad)

        marker_path.write_text(marker_text, encoding="utf-8")
        code, res = self.prune_run(db, out, now=NOW + 60)
        self.assertEqual((code, res["resumed"]["pruned_counts"]["fn_calls"]), (0, 1), res)
        self.assertEqual(seqs(db, "fn_calls", "seq"), [])
        self.assertFalse(marker_path.exists())

    def test_prune_without_an_off_host_remote_is_refused(self):
        db, out = self.tmp / "work.sqlite", self.tmp / "archive"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        before = table_rows(db)
        empty = self.tmp / "empty.json"
        empty.write_text("{}", encoding="utf-8")
        for label, extra in (("no_config", []), ("empty_remote", ["--backup-config", str(empty)]),
                             ("missing_file", ["--backup-config", str(self.tmp / "absent.json")])):
            with self.subTest(label):
                proc = self.run_tool("--store", str(db), "--out", str(out), "--now", str(NOW), "--prune", "--confirm", *extra)
                self.assertEqual(proc.returncode, 2, proc.stdout + proc.stderr)
                self.assertEqual(len(proc.stdout.splitlines()), 1)
                self.assertEqual(json.loads(proc.stdout)["code"], "off_host_required")
                self.assertEqual(table_rows(db), before)
                self.assertFalse(out.exists())
        # Refused before the store is opened: a store that is not there is the same refusal, not exit 1.
        proc = self.run_tool("--store", str(self.tmp / "none.sqlite"), "--out", str(out), "--prune", "--confirm")
        self.assertEqual((proc.returncode, json.loads(proc.stdout)["code"]), (2, "off_host_required"))
        # Without --prune no remote is needed.
        code, res = self.archive(db, out)
        self.assertEqual((code, res["mode"], res["off_host"]), (0, "export_only", None))

    def test_service_and_timer(self):
        service = SERVICE.read_text(encoding="utf-8").splitlines()
        exec_lines = [l for l in service if l.startswith("ExecStart=")]
        self.assertEqual(len(exec_lines), 1)
        words = exec_lines[0].split()
        self.assertIn(str("/root/workspace/platforms/lifecycle-platform/scripts/ap-store-archive"), words)
        for pair in (("--store", "/var/lib/ontology-platform/ont/v2/work.sqlite"),
                     ("--out", "/var/lib/agent-platform/store-archive"),
                     ("--backup-config", "/etc/agent-platform/backup.json")):
            self.assertEqual(words[words.index(pair[0]) + 1], pair[1])
        self.assertIn("--prune", words)
        self.assertIn("--confirm", words)
        self.assertNotIn("--vacuum", words)
        self.assertFalse([l for l in service if l.startswith("Environment=ONT_ROLE=")])
        self.assertIn("ConditionPathExists=!/var/lib/ontology-platform/ont/v2/backend.json", service)
        for line in ("NoNewPrivileges=yes", "ProtectKernelModules=yes", "ProtectKernelLogs=yes",
                     "ProtectKernelTunables=yes", "ProtectControlGroups=yes", "ProtectHostname=yes",
                     "LockPersonality=yes", "RestrictRealtime=yes", "RestrictSUIDSGID=yes",
                     "SystemCallArchitectures=native", "ProtectSystem=full", "Type=oneshot"):
            self.assertEqual(service.count(line), 1, line)
        timer = TIMER.read_text(encoding="utf-8").splitlines()
        self.assertIn("OnCalendar=*-*-* 04:10:00 UTC", timer)
        self.assertIn("Persistent=true", timer)
        self.assertIn("WantedBy=timers.target", timer)


class DrillTests(Base):
    """The archive read-back of scripts/restore-drill.sh, on fakes; the rest of the drill is ci/test_ops_drill_disk.py."""

    def setUp(self):
        super().setUp()
        write_exec(self.bin / "ont", "#!/bin/sh\ncat > /dev/null\necho '{\"status\":\"ok\",\"result\":{\"outcome\":\"applied\"}}'\n")
        self.poison.unlink(missing_ok=True)
        self.store = self.tmp / "store"
        self.store.mkdir()
        self.shm = self.tmp / "shm"
        self.shm.mkdir()
        self.archive_dir = self.tmp / "store-archive"
        backup = self.tmp / "backup.sqlite"
        con = sqlite3.connect(str(backup))
        for t in ("heads", "history", "action_log"):
            con.execute(f"CREATE TABLE {t} (id INTEGER PRIMARY KEY)")
            con.execute(f"INSERT INTO {t} DEFAULT VALUES")
        con.commit()
        con.close()
        sha = hashlib.sha256(backup.read_bytes()).hexdigest()
        enc = self.remote / "r" / "enc"
        enc.mkdir(parents=True)
        (enc / f"work-20261209T020000Z-{sha[:12]}.sqlite.gpg").write_bytes(b"FAKEPGP\n" + backup.read_bytes())

    def drill(self, cfg: dict, extra_env=None) -> tuple[subprocess.CompletedProcess, dict]:
        path = self.tmp / "backup.json"
        path.write_text(json.dumps(cfg), encoding="utf-8")
        env = dict(self.env)
        env.update({"AP_BACKUP_CONFIG": str(path), "AP_DRILL_SHM_BASE": str(self.shm), "ONT_ROLE": "measure"})
        env.update(extra_env or {})
        proc = subprocess.run(["bash", str(DRILL_SCRIPT)], capture_output=True, text=True, env=env, check=False)
        self.assertNotIn("DECOY", proc.stdout + proc.stderr)
        return proc, json.loads(proc.stdout.strip().splitlines()[-1])

    def make_archive(self) -> None:
        db = Path(tempfile.mkdtemp(dir=self.tmp)) / "work.sqlite"
        make_store(db, [(1, 10, DIGEST["a"], '{"n":1}')])
        code, res = self.archive(db, self.archive_dir)
        self.assertEqual(code, 0, res)

    def test_drill_reads_one_archived_row_back(self):
        self.make_archive()
        proc, summary = self.drill({"store": str(self.store), "remote": "r:enc", "archive": str(self.archive_dir)})
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertEqual(summary["status"], "ok")
        self.assertEqual(summary["archive_read"]["state"], "read")
        self.assertIn(summary["archive_read"]["table"], TABLES)

    def test_drill_fails_when_an_archived_row_cannot_be_read_back(self):
        self.make_archive()
        for p in self.archive_dir.glob("*.jsonl.gz"):
            p.write_bytes(b"not gzip")
        proc, summary = self.drill({"store": str(self.store), "remote": "r:enc", "archive": str(self.archive_dir)})
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertEqual((summary["status"], summary["code"]), ("failed", "archive_read_failed"))

        self.make_archive()
        proc, summary = self.drill(
            {"store": str(self.store), "remote": "r:enc", "archive": str(self.archive_dir)},
            extra_env={"AP_STORE_ARCHIVE_BIN": str(self.tmp / "missing")},
        )
        self.assertEqual((proc.returncode, summary["code"]), (1, "archive_read_failed"))

    def test_drill_without_an_archive_directory_reads_nothing(self):
        proc, summary = self.drill({"store": str(self.store), "remote": "r:enc"})
        self.assertEqual(proc.returncode, 0, proc.stdout + proc.stderr)
        self.assertIsNone(summary["archive_read"])
        proc, summary = self.drill({"store": str(self.store), "remote": "r:enc", "archive": str(self.archive_dir)})
        self.assertEqual((proc.returncode, summary["archive_read"]["state"]), (0, "no_directory"))
        self.archive_dir.mkdir()
        proc, summary = self.drill({"store": str(self.store), "remote": "r:enc", "archive": str(self.archive_dir)})
        self.assertEqual((proc.returncode, summary["archive_read"]["state"]), (0, "no_files"))


if __name__ == "__main__":
    unittest.main()
