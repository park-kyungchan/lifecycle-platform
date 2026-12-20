"""Closed-world systemd timer parity invariant (Wave 20 Bug #2 / Wave 21 PR-1b, S9).

Verifies parity across:
- `deploy/*.timer` stems (including `ont-backup`), `[Unit]` `Description=`, `[Timer]` schedule
  keys (strictly inside `[Timer]`), and backing `.service` units
- `crates/ap/src/deliver.rs` PG-disabled timers (comment-stripped, rejecting unparseable
  `const PG_*TIMER` declarations)
- `crates/ap/src/watch/detect.rs` `TIMERS` array (exhaustive tuple parsing, failing closed on
  any unparseable entry) and real `matches!((*name, backend), ...) { continue; }` backend gating
  inside the `TIMERS.iter()` loop
- `UNWATCHED_BY_DESIGN` with non-empty reasons and zero stale keys
"""
from __future__ import annotations

import re
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEPLOY_DIR = REPO / "deploy"
DELIVER_RS = REPO / "crates/ap/src/deliver.rs"
DETECT_RS = REPO / "crates/ap/src/watch/detect.rs"

PG_TIMER_DECL_RE = re.compile(r"\bconst\s+PG_[A-Z_]*TIMER\b\s*:\s*&str\s*=\s*\"([^\"]*)\"")
PG_TIMER_VALID_RE = re.compile(r"^([a-z0-9-]+)\.timer$")
TIMERS_BLOCK_RE = re.compile(r"\bpub\s+const\s+TIMERS\s*:\s*\[[^\]]+\]\s*=\s*\[(.*?)\];", re.DOTALL)
TIMER_ENTRY_EXACT_RE = re.compile(r'^\(\s*"([a-z0-9-]+)"\s*,\s*[0-9_]+\s*\)$')
TIMERS_LOOP_RE = re.compile(r"\bfor\b[^{]*\bTIMERS\.iter\(\)[^{]*\{")
MATCHES_CONTINUE_RE = re.compile(
    r"\bif\s+matches!\s*\(\s*\(\s*\*?name\s*,\s*backend\s*\)\s*,(.*?)\)\s*\{\s*continue;\s*\}",
    re.DOTALL,
)
PG_GATED_ARM_RE = re.compile(
    r'\(\s*"([a-z0-9-]+)"\s*,\s*(?:crate::deliver::)?StoreBackend::Pg\s*\)'
)
SQLITE_ONLY_ARM_RE = re.compile(r'\(\s*"([a-z0-9-]+)"\s*,\s*(?:crate::deliver::)?SqliteOnly\s*\)')
SCHEDULE_KEYS = frozenset({"OnCalendar", "OnUnitActiveSec", "OnUnitInactiveSec"})

# Every deployed timer intentionally excluded from watch/detect.rs TIMERS, with explicit reason.
UNWATCHED_BY_DESIGN: dict[str, str] = {
    "ap-bypass-audit": "auxiliary hourly audit report; non-critical to control-plane liveness",
    "ap-credit-feed": "hourly billing/credit telemetry feed; staleness surfaced by feed age",
    "ap-dashboard-feed": "push dashboard projection with internal delta-hash dedup and heartbeat",
    "ap-disk-auto-prune": "dry-run Wave 19B disk auto-prune scheduled every 6 hours",
    "ap-load-series": "high-frequency 1-minute load series telemetry collector",
    "ap-local-hygiene": "daily Tier 3 rebuildable cache hygiene job",
    "ap-measure-sessions": "hourly session measurement rollup; non-blocking telemetry",
    "ap-merge": "1-minute fallback sweep; merge state tracked directly by ap-deliver/queue",
    "ap-pg-dump-hot": "15-minute hot pg_dump complementing daily ap-pg-dump (watched)",
    "ap-record-triage": "post-delivery and daily record triage helper",
    "ap-size-report": "daily store-size and slice-memory report collector",
}


def _strip_rust_comments(text: str) -> str:
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif text[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    if text[i] == "\n":
                        out.append("\n")
                    i += 1
            out.append(" ")
            continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    j += 2
                    continue
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            out.append(text[i:j])
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _extract_brace_block(text: str, open_brace_idx: int) -> str:
    depth = 0
    i = open_brace_idx
    n = len(text)
    while i < n:
        ch = text[i]
        if ch == "{":
            depth += 1
        elif ch == "}":
            depth -= 1
            if depth == 0:
                return text[open_brace_idx + 1 : i]
        i += 1
    raise AssertionError("unclosed brace block in Rust source")


def _split_top_level_tuples(block: str) -> list[str]:
    """Split a Rust slice body into top-level elements respecting parentheses."""
    items: list[str] = []
    buf: list[str] = []
    depth = 0
    for ch in block:
        if ch == "(":
            depth += 1
            buf.append(ch)
        elif ch == ")":
            depth -= 1
            buf.append(ch)
        elif ch == "," and depth == 0:
            elem = "".join(buf).strip()
            if elem:
                items.append(elem)
            buf = []
        else:
            buf.append(ch)
    tail = "".join(buf).strip()
    if tail:
        items.append(tail)
    return items


def _parse_ini_sections(text: str) -> dict[str, list[tuple[str, str]]]:
    sections: dict[str, list[tuple[str, str]]] = {}
    current = ""
    for raw in text.splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1].strip()
            sections.setdefault(current, [])
            continue
        if "=" in line:
            k, v = line.split("=", 1)
            sections.setdefault(current, []).append((k.strip(), v.strip()))
    return sections


def parse_deployed_timers(deploy_dir: Path) -> set[str]:
    timer_files = sorted(deploy_dir.glob("*.timer"))
    stems = {p.stem for p in timer_files}
    if not stems:
        raise AssertionError(f"no *.timer files found under {deploy_dir}")
    for tf in timer_files:
        sections = _parse_ini_sections(tf.read_text(encoding="utf-8"))
        unit_entries = dict(sections.get("Unit", []))
        if not unit_entries.get("Description"):
            raise AssertionError(f"{tf.name}: missing non-empty Description= in [Unit]")
        timer_entries = sections.get("Timer", [])
        if not any(k in SCHEDULE_KEYS and v for k, v in timer_entries):
            raise AssertionError(
                f"{tf.name}: missing schedule key (OnCalendar/OnUnitActiveSec/OnUnitInactiveSec) in [Timer]"
            )
        timer_map = dict(timer_entries)
        unit_name = timer_map.get("Unit") or f"{tf.stem}.service"
        if not (deploy_dir / unit_name).is_file():
            raise AssertionError(f"{tf.name}: backing unit {unit_name!r} missing under {deploy_dir}")
    return stems


def parse_pg_disabled_timers(deliver_text: str) -> set[str]:
    code = _strip_rust_comments(deliver_text)
    raw_matches = PG_TIMER_DECL_RE.findall(code)
    if not raw_matches:
        raise AssertionError("expected >= 1 PG_*TIMER constant in deliver.rs")
    found: set[str] = set()
    for val in raw_matches:
        m = PG_TIMER_VALID_RE.fullmatch(val)
        if not m:
            raise AssertionError(f"unparseable PG_*TIMER value in deliver.rs: {val!r}")
        found.add(m.group(1))
    return found


def parse_watched_timers(detect_text: str) -> tuple[set[str], set[str]]:
    code = _strip_rust_comments(detect_text)
    m = TIMERS_BLOCK_RE.search(code)
    if not m:
        raise AssertionError("could not locate pub const TIMERS block in watch/detect.rs")

    watched: set[str] = set()
    for elem in _split_top_level_tuples(m.group(1)):
        em = TIMER_ENTRY_EXACT_RE.fullmatch(elem)
        if not em:
            raise AssertionError(f"unparseable entry in watch/detect.rs TIMERS: {elem!r}")
        watched.add(em.group(1))
    if not watched:
        raise AssertionError("expected >= 1 timer entry in watch/detect.rs TIMERS")

    # Extract actual `matches!((*name, backend), ...) { continue; }` gates inside the TIMERS loop.
    pg_gated: set[str] = set()
    loop_m = TIMERS_LOOP_RE.search(code)
    if loop_m:
        loop_body = _extract_brace_block(code, loop_m.end() - 1)
        for gate_m in MATCHES_CONTINUE_RE.finditer(loop_body):
            arms = gate_m.group(1)
            pg_gated.update(PG_GATED_ARM_RE.findall(arms))
            pg_gated.update(SQLITE_ONLY_ARM_RE.findall(arms))
    return watched, pg_gated


def validate_systemd_timers(
    deploy_dir: Path,
    deliver_text: str,
    detect_text: str,
    unwatched_by_design: dict[str, str] = UNWATCHED_BY_DESIGN,
) -> None:
    deployed = parse_deployed_timers(deploy_dir)
    if "ont-backup" not in deployed:
        raise AssertionError("expected ont-backup.timer in deploy/")
    pg_disabled = parse_pg_disabled_timers(deliver_text)
    watched, pg_gated = parse_watched_timers(detect_text)

    # (a) Every watched timer must exist in deploy/.
    unknown_watched = sorted(watched - deployed)
    if unknown_watched:
        raise AssertionError(f"watched timer(s) missing from deploy/: {unknown_watched}")

    # (b) Every timer both watched and PG-disabled must carry PG/SqliteOnly continue-gate in loop.
    ungated = sorted((watched & pg_disabled) - pg_gated)
    if ungated:
        raise AssertionError(
            f"PG-disabled timer(s) watched without SqliteOnly / StoreBackend::Pg gating: {ungated}"
        )

    # (c) Every unwatched deployed timer must be declared with a non-empty reason (zero stale keys).
    for stem, reason in sorted(unwatched_by_design.items()):
        if not isinstance(reason, str) or not reason.strip():
            raise AssertionError(f"UNWATCHED_BY_DESIGN[{stem!r}] must have a non-empty reason")

    unwatched_actual = deployed - watched
    unexplained = sorted(unwatched_actual - set(unwatched_by_design))
    if unexplained:
        raise AssertionError(
            f"deployed timer(s) neither watched nor in UNWATCHED_BY_DESIGN: {unexplained}"
        )

    stale = sorted(set(unwatched_by_design) - unwatched_actual)
    if stale:
        raise AssertionError(
            f"stale key(s) in UNWATCHED_BY_DESIGN (removed or now watched): {stale}"
        )


class SystemdTimersInvariantTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.deliver_text = DELIVER_RS.read_text(encoding="utf-8")
        cls.detect_text = DETECT_RS.read_text(encoding="utf-8")

    # spec: specs/ap/rsi.md#R5
    # spec: specs/ap/rsi.md#R1
    def test_live_systemd_timers_satisfy_closed_world_parity(self) -> None:
        validate_systemd_timers(DEPLOY_DIR, self.deliver_text, self.detect_text)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_pg_disabled_timer_without_real_continue_gate(self) -> None:
        # Commented-out StoreBackend::Pg must NOT satisfy gating.
        commented_detect = (
            'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
            'fn f(backend: Backend) {\n'
            '  for (name, _) in TIMERS.iter() {\n'
            '    // if matches!((*name, backend), ("ap-store-archive", crate::deliver::StoreBackend::Pg)) { continue; }\n'
            '  }\n'
            '}\n'
        )
        with self.assertRaisesRegex(AssertionError, r"without SqliteOnly / StoreBackend::Pg gating.*ap-store-archive"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, commented_detect)

        # Removing `continue;` inside the matches! block must fail.
        no_continue = (
            'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
            'fn f(backend: Backend) {\n'
            '  for (name, _) in TIMERS.iter() {\n'
            '    if matches!((*name, backend), ("ap-store-archive", crate::deliver::StoreBackend::Pg)) { log(); }\n'
            '  }\n'
            '}\n'
        )
        with self.assertRaisesRegex(AssertionError, r"without SqliteOnly / StoreBackend::Pg gating.*ap-store-archive"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, no_continue)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_whitespace_pg_timer_decl_and_malformed_timers_tuple(self) -> None:
        extra_decl = self.deliver_text + '\nconst PG_WATCH_TIMER : &str = "ap-watch.timer";\n'
        with self.assertRaisesRegex(AssertionError, r"without SqliteOnly / StoreBackend::Pg gating.*ap-watch"):
            validate_systemd_timers(DEPLOY_DIR, extra_decl, self.detect_text)

        bad_tuple = self.detect_text.replace(
            '("ap-store-archive", 86_400),',
            '("ap-store-archive", 86_400),\n    ( "absent-timer", 60),',
        )
        with self.assertRaisesRegex(AssertionError, r"missing from deploy/.*absent-timer"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, bad_tuple)

        unparseable = self.detect_text.replace(
            '("ap-store-archive", 86_400),',
            '("ap-store-archive", INTERVAL),',
        )
        with self.assertRaisesRegex(AssertionError, "unparseable entry"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, unparseable)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_undeclared_new_deployed_timer(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            for src in DEPLOY_DIR.iterdir():
                if src.is_file() and src.suffix in (".timer", ".service"):
                    (d / src.name).write_text(src.read_text(encoding="utf-8"), encoding="utf-8")
            (d / "ap-new.timer").write_text(
                "[Unit]\nDescription=new test timer\n[Timer]\nOnCalendar=hourly\n",
                encoding="utf-8",
            )
            (d / "ap-new.service").write_text("[Unit]\nDescription=new test svc\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, r"neither watched nor in UNWATCHED_BY_DESIGN.*ap-new"):
                validate_systemd_timers(d, self.deliver_text, self.detect_text)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_stale_unwatched_key(self) -> None:
        bad = dict(UNWATCHED_BY_DESIGN)
        bad["ap-nonexistent"] = "stale entry"
        with self.assertRaisesRegex(AssertionError, r"stale key.*UNWATCHED_BY_DESIGN.*ap-nonexistent"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, self.detect_text, bad)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_schedule_in_unit_section_or_missing_service(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ont-backup.timer").write_text(
                "[Unit]\nDescription=backup\nOnCalendar=hourly\n[Timer]\n",
                encoding="utf-8",
            )
            (d / "ont-backup.service").write_text("[Unit]\nDescription=backup\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, r"missing schedule key.*\[Timer\]"):
                validate_systemd_timers(d, self.deliver_text, self.detect_text)
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ont-backup.timer").write_text(
                "[Unit]\nDescription=backup\n[Timer]\nOnCalendar=hourly\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "backing unit .* missing"):
                validate_systemd_timers(d, self.deliver_text, self.detect_text)


if __name__ == "__main__":
    unittest.main()
