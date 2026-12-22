"""Closed-world systemd timer parity invariant (Wave 20 Bug #2 / Wave 21 PR-1b, S9).

Verifies parity across:
- `deploy/*.timer` stems (including `ont-backup`), `[Unit]` `Description=`, effective `[Timer]`
  schedule keys (respecting systemd `\\` line continuations and empty-value resets like
  `OnCalendar=`), and backing `.service` units
- `crates/ap/src/deliver.rs` PG-disabled timers (comment- and raw-string-stripped; fails closed
  on any `const PG_*TIMER` whose RHS is not a plain `"<stem>.timer"` literal)
- `crates/ap/src/watch/detect.rs` `TIMERS` array (exhaustive tuple parsing) and strict
  guard-free `matches!((*name, backend), ...) { continue; }` arms inside the `TIMERS.iter()` loop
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

PG_TIMER_NAME_RE = re.compile(r"^PG_[A-Z0-9_]*TIMER$")
PG_TIMER_VALID_RE = re.compile(r"^([a-z0-9-]+)\.timer$")
TIMERS_BLOCK_RE = re.compile(r"\bpub\s+const\s+TIMERS\s*:\s*\[[^\]]+\]\s*=\s*\[(.*?)\];", re.DOTALL)
TIMER_ENTRY_EXACT_RE = re.compile(r'^\(\s*"([a-z0-9-]+)"\s*,\s*[0-9_]+\s*\)$')
TIMERS_LOOP_RE = re.compile(r"\bfor\b[^{]*\bTIMERS\.iter\(\)[^{]*\{")
MATCHES_CONTINUE_RE = re.compile(
    r"\bif\s+matches!\s*\(\s*\(\s*\*?name\s*,\s*backend\s*\)\s*,(.*?)\)\s*\{\s*continue;\s*\}",
    re.DOTALL,
)
STRICT_ARM_RE = re.compile(
    r'^\(\s*"([a-z0-9-]+)"\s*,\s*(?:crate::deliver::)?(StoreBackend::Pg|StoreBackend::Sqlite|SqliteOnly)\s*\)$'
)
SCHEDULE_KEYS = frozenset({"OnCalendar", "OnUnitActiveSec", "OnUnitInactiveSec"})
RESET_SCHEDULE_KEYS = SCHEDULE_KEYS | frozenset(
    {"OnBootSec", "OnActiveSec", "OnStartupSec", "OnClockChangeSec", "OnTimezoneChangeSec"}
)

UNWATCHED_BY_DESIGN: dict[str, str] = {
    "ap-bypass-audit": "auxiliary hourly audit report; non-critical to control-plane liveness",
    "ap-credit-feed": "hourly billing/credit telemetry feed; staleness surfaced by feed age",
    "ap-dashboard-feed": "dashboard projection and host heartbeat; the Worker that receives it tells the owner when it stops",
    "ap-disk-auto-prune": "dry-run Wave 19B disk auto-prune scheduled every 6 hours",
    "ap-load-series": "high-frequency 1-minute load series telemetry collector",
    "ap-local-hygiene": "daily Tier 3 rebuildable cache hygiene job",
    "ap-measure-sessions": "hourly session measurement rollup; non-blocking telemetry",
    "ap-merge": "1-minute fallback sweep; merge state tracked directly by ap-deliver/queue",
    "ap-pg-archive-fn-calls": "daily PG17 fn_calls cold-archive gated by backend.json; non-critical to control-plane liveness",
    "ap-pg-dump-hot": "15-minute hot pg_dump complementing daily ap-pg-dump (watched)",
    "ap-record-triage": "post-delivery and daily record triage helper",
    "ap-size-report": "daily store-size and slice-memory report collector",
    "ont-backup-academy": "hourly isolated academy store backup; separate from main ont-backup watch",
}


def _strip_rust_comments_and_nonplain_strings(text: str) -> str:
    """Strip Rust line/block comments and raw/byte/C string literals (keeping plain `"..."`)."""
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
        # Skip char / byte char literals so `'"'` never desynchronizes string scanning.
        c_idx = i if ch == "'" else (i + 1 if ch == "b" and nxt == "'" and not (i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_")) else -1)
        if c_idx != -1 and c_idx + 2 < n:
            if text[c_idx + 1] == "\\":
                close = text.find("'", c_idx + 2)
                if close != -1 and close - c_idx <= 12:
                    out.append(text[i : close + 1])
                    i = close + 1
                    continue
            elif text[c_idx + 2] == "'":
                out.append(text[i : c_idx + 3])
                i = c_idx + 3
                continue
        ident_start = not (i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"))
        r_idx = -1
        if ident_start and ch == "r" and nxt in ('"', "#"):
            r_idx = i
        elif ident_start and ch in ("b", "c") and nxt == "r" and i + 2 < n and text[i + 2] in ('"', "#"):
            r_idx = i + 1
        if r_idx != -1:
            j = r_idx + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                end_delim = '"' + "#" * hashes
                close = text.find(end_delim, j + 1)
                if close != -1:
                    out.append("__NONPLAIN_STR__" + "\n" * text[i : close + len(end_delim)].count("\n"))
                    i = close + len(end_delim)
                    continue
        if ident_start and ch in ("b", "c") and nxt == '"':
            j = i + 2
            nl = 0
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    nl += text[j : j + 2].count("\n")
                    j += 2
                    continue
                if text[j] == "\n":
                    nl += 1
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            out.append("__NONPLAIN_STR__" + "\n" * nl)
            i = j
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


def _split_top_level(block: str, sep: str) -> list[str]:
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
        elif ch == sep and depth == 0:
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
    """Parse systemd unit INI honoring backslash continuations and comments inside them."""
    logical_lines: list[str] = []
    buf = ""
    for raw in text.splitlines():
        stripped = raw.strip()
        if stripped.startswith(("#", ";")):
            # Per systemd.syntax(5), comment lines inside a continuation are ignored without ending it.
            continue
        if not buf and not stripped:
            continue
        if raw.endswith("\\") and not raw.endswith("\\\\"):
            buf += raw[:-1].rstrip() + " "
        else:
            logical_lines.append((buf + raw).strip())
            buf = ""
    if buf:
        logical_lines.append(buf.strip())

    sections: dict[str, list[tuple[str, str]]] = {}
    current = ""
    for line in logical_lines:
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


def _effective_schedule_present(timer_entries: list[tuple[str, str]]) -> bool:
    """In systemd.timer(5), an empty assignment to any timer trigger key resets ALL prior expressions."""
    has_active = False
    for k, v in timer_entries:
        if k in RESET_SCHEDULE_KEYS and not v:
            has_active = False
        elif k in SCHEDULE_KEYS and v:
            has_active = True
    return has_active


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
        if not _effective_schedule_present(timer_entries):
            raise AssertionError(
                f"{tf.name}: missing effective schedule key (OnCalendar/OnUnitActiveSec/OnUnitInactiveSec) in [Timer]"
            )
        timer_map = dict(timer_entries)
        unit_name = timer_map.get("Unit") or f"{tf.stem}.service"
        if not (deploy_dir / unit_name).is_file():
            raise AssertionError(f"{tf.name}: backing unit {unit_name!r} missing under {deploy_dir}")
    return stems


def parse_pg_disabled_timers(deliver_text: str) -> set[str]:
    code = _strip_rust_comments_and_nonplain_strings(deliver_text)
    found: set[str] = set()
    # Match ANY `const [r#]PG_*TIMER ... = <rhs>;` (including digits and raw identifiers).
    for m in re.finditer(r"\bconst\s+(?:r#)?(PG_[A-Z0-9_]*TIMER)\b\s*:\s*[^=]+=\s*([^;]+);", code):
        name, rhs = m.group(1), m.group(2).strip()
        if not PG_TIMER_NAME_RE.fullmatch(name):
            continue
        sm = re.fullmatch(r'"([^"]*)"', rhs)
        if not sm:
            raise AssertionError(f"unparseable PG_*TIMER RHS for {name}: {rhs!r}")
        vm = PG_TIMER_VALID_RE.fullmatch(sm.group(1))
        if not vm:
            raise AssertionError(f"unparseable PG_*TIMER value for {name}: {sm.group(1)!r}")
        found.add(vm.group(1))
    if not found:
        raise AssertionError("expected >= 1 PG_*TIMER constant in deliver.rs")
    return found


def parse_watched_timers(detect_text: str) -> tuple[set[str], set[str]]:
    code = _strip_rust_comments_and_nonplain_strings(detect_text)
    m = TIMERS_BLOCK_RE.search(code)
    if not m:
        raise AssertionError("could not locate pub const TIMERS block in watch/detect.rs")

    watched: set[str] = set()
    for elem in _split_top_level(m.group(1), ","):
        em = TIMER_ENTRY_EXACT_RE.fullmatch(elem)
        if not em:
            raise AssertionError(f"unparseable entry in watch/detect.rs TIMERS: {elem!r}")
        watched.add(em.group(1))
    if not watched:
        raise AssertionError("expected >= 1 timer entry in watch/detect.rs TIMERS")

    pg_gated: set[str] = set()
    loop_m = TIMERS_LOOP_RE.search(code)
    if loop_m:
        loop_body = _extract_brace_block(code, loop_m.end() - 1)
        for gate_m in MATCHES_CONTINUE_RE.finditer(loop_body):
            # Reject gates nested inside any enclosing conditional/block (e.g. `if false { ... }`).
            prefix = loop_body[: gate_m.start()]
            brace_depth = prefix.count("{") - prefix.count("}")
            if brace_depth != 0:
                raise AssertionError(
                    f"TIMERS backend gate must sit unconditionally at loop top level (depth={brace_depth})"
                )
            arms_raw = gate_m.group(1).strip()
            if re.search(r"\bif\b", arms_raw):
                raise AssertionError(f"guarded matches! arm forbidden in TIMERS backend gate: {arms_raw!r}")
            for arm in _split_top_level(arms_raw, "|"):
                am = STRICT_ARM_RE.fullmatch(arm)
                if not am:
                    raise AssertionError(f"unparseable TIMERS backend gate arm: {arm!r}")
                stem, backend = am.group(1), am.group(2)
                if backend in ("StoreBackend::Pg", "SqliteOnly"):
                    pg_gated.add(stem)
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

    unknown_watched = sorted(watched - deployed)
    if unknown_watched:
        raise AssertionError(f"watched timer(s) missing from deploy/: {unknown_watched}")

    ungated = sorted((watched & pg_disabled) - pg_gated)
    if ungated:
        raise AssertionError(
            f"PG-disabled timer(s) watched without SqliteOnly / StoreBackend::Pg gating: {ungated}"
        )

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
    def test_rejects_guarded_commented_or_raw_string_backend_gates(self) -> None:
        cases = (
            (
                "guarded_if_false",
                'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
                'fn f(backend: Backend) {\n'
                '  for (name, _) in TIMERS.iter() {\n'
                '    if matches!((*name, backend), ("ap-store-archive", crate::deliver::StoreBackend::Pg) if false) { continue; }\n'
                '  }\n}\n',
                r"guarded matches! arm forbidden",
            ),
            (
                "raw_string_fake",
                'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
                'fn f(backend: Backend) {\n'
                '  for (name, _) in TIMERS.iter() {\n'
                '    let _ = r#"if matches!((*name, backend), ("ap-store-archive", crate::deliver::StoreBackend::Pg)) { continue; }"#;\n'
                '  }\n}\n',
                r"without SqliteOnly / StoreBackend::Pg gating.*ap-store-archive",
            ),
            (
                "nested_if_false_block",
                'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
                'fn f(backend: Backend) {\n'
                '  for (name, _) in TIMERS.iter() {\n'
                '    if false { if matches!((*name, backend), ("ap-store-archive", crate::deliver::StoreBackend::Pg)) { continue; } }\n'
                '  }\n}\n',
                r"must sit unconditionally at loop top level",
            ),
            (
                "no_continue",
                'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
                'fn f(backend: Backend) {\n'
                '  for (name, _) in TIMERS.iter() {\n'
                '    if matches!((*name, backend), ("ap-store-archive", crate::deliver::StoreBackend::Pg)) { log(); }\n'
                '  }\n}\n',
                r"without SqliteOnly / StoreBackend::Pg gating.*ap-store-archive",
            ),
        )
        for label, body, pattern in cases:
            with self.subTest(label=label):
                with self.assertRaisesRegex(AssertionError, pattern):
                    validate_systemd_timers(DEPLOY_DIR, self.deliver_text, body)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_raw_spaced_or_concat_pg_timer_decl(self) -> None:
        for decl in (
            'const PG_WATCH_TIMER: &str = r"ap-watch.timer";',
            'const PG_WATCH_TIMER : & str = concat!("ap-watch", ".timer");',
            'const r#PG_WATCH2_TIMER: &str = r"ap-watch.timer";',
        ):
            with self.subTest(decl=decl):
                with self.assertRaisesRegex(AssertionError, "unparseable PG_\\*TIMER RHS"):
                    validate_systemd_timers(DEPLOY_DIR, self.deliver_text + "\n" + decl + "\n", self.detect_text)

        bad_tuple = self.detect_text.replace(
            '("ap-store-archive", 86_400),',
            '("ap-store-archive", 86_400),\n    ( "absent-timer", 60),',
        )
        with self.assertRaisesRegex(AssertionError, r"missing from deploy/.*absent-timer"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, bad_tuple)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_reset_schedule_and_continuation_section_spoof(self) -> None:
        for reset_key in ("OnCalendar=", "OnBootSec=", "OnActiveSec=", "OnStartupSec="):
            with self.subTest(reset_key=reset_key), tempfile.TemporaryDirectory() as tmp:
                d = Path(tmp)
                (d / "ont-backup.timer").write_text(
                    f"[Unit]\nDescription=backup\n[Timer]\nOnUnitActiveSec=10m\n{reset_key}\n",
                    encoding="utf-8",
                )
                (d / "ont-backup.service").write_text("[Unit]\nDescription=backup\n", encoding="utf-8")
                with self.assertRaisesRegex(AssertionError, "missing effective schedule key"):
                    validate_systemd_timers(d, self.deliver_text, self.detect_text)

        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ont-backup.timer").write_text(
                "[Unit]\nDescription=backup \\\n# comment inside continuation\n[Timer]\nOnCalendar=hourly\n",
                encoding="utf-8",
            )
            (d / "ont-backup.service").write_text("[Unit]\nDescription=backup\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "missing effective schedule key"):
                validate_systemd_timers(d, self.deliver_text, self.detect_text)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_undeclared_new_deployed_timer_and_stale_key(self) -> None:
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

        bad = dict(UNWATCHED_BY_DESIGN)
        bad["ap-nonexistent"] = "stale entry"
        with self.assertRaisesRegex(AssertionError, r"stale key.*UNWATCHED_BY_DESIGN.*ap-nonexistent"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, self.detect_text, bad)

    # spec: specs/ap/deliver.md#R48
    def test_ont_backup_academy_service_guards_missing_config(self) -> None:
        sections = _parse_ini_sections(
            (DEPLOY_DIR / "ont-backup-academy.service").read_text(encoding="utf-8")
        )
        self.assertIn(
            ("ConditionPathExists", "/etc/agent-platform/backup-academy.json"),
            sections.get("Unit", []),
        )
        self.assertIn(
            ("Environment", "AP_BACKUP_CONFIG=/etc/agent-platform/backup-academy.json"),
            sections.get("Service", []),
        )


if __name__ == "__main__":
    unittest.main()
