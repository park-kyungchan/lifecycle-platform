"""Closed-world systemd timer parity invariant (Wave 20 Bug #2 / Wave 21 PR-1b, S9).

Verifies parity across:
- `deploy/*.timer` stems (including `ont-backup`), `[Unit]` `Description=`, effective `[Timer]`
  schedule keys (respecting systemd `\\` line continuations and empty-value resets like
  `OnCalendar=`), and backing `.service` units
- `crates/ap/src/watch/detect.rs` `TIMERS` array (comment- and raw-string-stripped, exhaustive tuple parsing):
  every watched timer is deployed, and every deployed one is watched or named below
- `UNWATCHED_BY_DESIGN` with non-empty reasons and zero stale keys
"""
from __future__ import annotations

import re
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEPLOY_DIR = REPO / "deploy"
DETECT_RS = REPO / "crates/ap/src/watch/detect.rs"

TIMERS_BLOCK_RE = re.compile(r"\bpub\s+const\s+TIMERS\s*:\s*\[[^\]]+\]\s*=\s*\[(.*?)\];", re.DOTALL)
TIMER_ENTRY_EXACT_RE = re.compile(r'^\(\s*"([a-z0-9-]+)"\s*,\s*[0-9_]+\s*\)$')
SCHEDULE_KEYS = frozenset({"OnCalendar", "OnUnitActiveSec", "OnUnitInactiveSec"})
RESET_SCHEDULE_KEYS = SCHEDULE_KEYS | frozenset(
    {"OnBootSec", "OnActiveSec", "OnStartupSec", "OnClockChangeSec", "OnTimezoneChangeSec"}
)

# A timer that is not in TIMERS stands here with what tells of its silence instead.
UNWATCHED_BY_DESIGN: dict[str, str] = {
    "ap-dashboard-feed": "dashboard projection and host heartbeat; the Worker that receives it tells the owner when it stops",
    "ont-backup-academy": "hourly backup of the academy store; `records` finds its missing copy (specs/ap/watch.md R13, `backup copy stale academy`)",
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


def parse_watched_timers(detect_text: str) -> set[str]:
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

    return watched


def validate_systemd_timers(
    deploy_dir: Path,
    detect_text: str,
    unwatched_by_design: dict[str, str] = UNWATCHED_BY_DESIGN,
) -> None:
    deployed = parse_deployed_timers(deploy_dir)
    if "ont-backup" not in deployed:
        raise AssertionError("expected ont-backup.timer in deploy/")
    watched = parse_watched_timers(detect_text)

    unknown_watched = sorted(watched - deployed)
    if unknown_watched:
        raise AssertionError(f"watched timer(s) missing from deploy/: {unknown_watched}")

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


# Services allowed to run in night.slice outside the [15:00Z, 21:00Z] nightly window,
# mapped to the exact OnCalendar= tuple each must declare and nothing else:
# ap-measure-sessions runs every four hours, day and night, under night.slice's idle weight and 50 % cap.
NIGHT_SLICE_EXACT_CALENDARS: dict[str, tuple[str, ...]] = {
    "ap-measure-sessions": ("*-*-* 02/4:52:10 UTC",),
}


def validate_night_slice_units(
    deploy_dir: Path,
    exact_calendars: dict[str, tuple[str, ...]] | None = None,
) -> list[str]:
    """Every service in night.slice carries no CPUQuota= of its own and starts in [15:00Z, 21:00Z] (or matches its exact exception)."""
    if exact_calendars is None:
        exact_calendars = NIGHT_SLICE_EXACT_CALENDARS
    night_services: list[str] = []
    window_start = 15 * 3600
    window_end = 21 * 3600
    for sf in sorted(deploy_dir.glob("*.service")):
        sections = _parse_ini_sections(sf.read_text(encoding="utf-8"))
        svc_entries = sections.get("Service", [])
        slices = [v for k, v in svc_entries if k == "Slice"]
        if "night.slice" not in slices:
            continue
        night_services.append(sf.stem)
        quotas = [v for k, v in svc_entries if k == "CPUQuota"]
        if quotas:
            raise AssertionError(
                f"{sf.name}: service in night.slice must not carry CPUQuota= of its own: {quotas}"
            )
        tf = deploy_dir / f"{sf.stem}.timer"
        if not tf.is_file():
            raise AssertionError(f"{sf.name}: missing backing timer {tf.name}")
        t_sections = _parse_ini_sections(tf.read_text(encoding="utf-8"))
        cals = [v for k, v in t_sections.get("Timer", []) if k == "OnCalendar"]
        if not cals:
            raise AssertionError(f"{tf.name}: service in night.slice requires an OnCalendar= trigger")
        if sf.stem in exact_calendars:
            expected = list(exact_calendars[sf.stem])
            if cals != expected:
                raise AssertionError(
                    f"{tf.name}: night.slice exception requires exact OnCalendar= {expected!r}, got {cals!r}"
                )
            continue
        for cal in cals:
            m = re.fullmatch(r"\*-\*-\*\s+(\d{2}):(\d{2}):(\d{2})\s+UTC", cal)
            if not m:
                raise AssertionError(f"{tf.name}: unexpected OnCalendar= format for night.slice: {cal!r}")
            hh, mm, ss = (int(m.group(1)), int(m.group(2)), int(m.group(3)))
            sec = hh * 3600 + mm * 60 + ss
            if not (window_start <= sec <= window_end):
                raise AssertionError(
                    f"{tf.name}: night.slice timer must start between 15:00Z and 21:00Z, got {cal!r}"
                )
    if not night_services:
        raise AssertionError(f"expected at least one service in night.slice under {deploy_dir}")
    return night_services


class SystemdTimersInvariantTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.detect_text = DETECT_RS.read_text(encoding="utf-8")

    # spec: specs/ap/rsi.md#R5
    # spec: specs/ap/rsi.md#R1
    def test_live_systemd_timers_satisfy_closed_world_parity(self) -> None:
        validate_systemd_timers(DEPLOY_DIR, self.detect_text)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_a_watched_timer_that_is_not_deployed(self) -> None:
        bad_tuple = self.detect_text.replace(
            '("ap-pg-dump", 86_400),',
            '("ap-pg-dump", 86_400),\n    ( "absent-timer", 60),',
        )
        with self.assertRaisesRegex(AssertionError, r"missing from deploy/.*absent-timer"):
            validate_systemd_timers(DEPLOY_DIR, bad_tuple)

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
                    validate_systemd_timers(d, self.detect_text)

        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ont-backup.timer").write_text(
                "[Unit]\nDescription=backup \\\n# comment inside continuation\n[Timer]\nOnCalendar=hourly\n",
                encoding="utf-8",
            )
            (d / "ont-backup.service").write_text("[Unit]\nDescription=backup\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "missing effective schedule key"):
                validate_systemd_timers(d, self.detect_text)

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
                validate_systemd_timers(d, self.detect_text)

        bad = dict(UNWATCHED_BY_DESIGN)
        bad["ap-nonexistent"] = "stale entry"
        with self.assertRaisesRegex(AssertionError, r"stale key.*UNWATCHED_BY_DESIGN.*ap-nonexistent"):
            validate_systemd_timers(DEPLOY_DIR, self.detect_text, bad)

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

    def test_night_slice_services_have_no_cpu_quota_and_run_in_night_window(self) -> None:
        night_services = validate_night_slice_units(DEPLOY_DIR)
        self.assertEqual(
            night_services,
            [
                "ap-disk-series",
                "ap-live-copy",
                "ap-measure-sessions",
                "ap-pg-dump",
                "ap-storage-check",
            ],
        )

    def test_rejects_night_slice_with_cpu_quota_or_outside_window(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ap-job.service").write_text(
                "[Unit]\nDescription=job\n[Service]\nSlice=night.slice\nCPUQuota=15%\n",
                encoding="utf-8",
            )
            (d / "ap-job.timer").write_text(
                "[Unit]\nDescription=job\n[Timer]\nOnCalendar=*-*-* 16:00:00 UTC\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "must not carry CPUQuota="):
                validate_night_slice_units(d)

        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ap-job.service").write_text(
                "[Unit]\nDescription=job\n[Service]\nSlice=night.slice\n",
                encoding="utf-8",
            )
            (d / "ap-job.timer").write_text(
                "[Unit]\nDescription=job\n[Timer]\nOnCalendar=*-*-* 02:04:10 UTC\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "between 15:00Z and 21:00Z"):
                validate_night_slice_units(d)

    def test_night_slice_exception_is_exact_and_single_unit(self) -> None:
        for cal_block in (
            "OnCalendar=*-*-* 03/4:52:10 UTC\n",
            "OnCalendar=*-*-* 16:00:00 UTC\n",
            "OnCalendar=*-*-* 02/4:52:10 UTC\nOnCalendar=*-*-* 16:00:00 UTC\n",
        ):
            with self.subTest(cal_block=cal_block), tempfile.TemporaryDirectory() as tmp:
                d = Path(tmp)
                (d / "ap-measure-sessions.service").write_text(
                    "[Unit]\nDescription=measure\n[Service]\nSlice=night.slice\n",
                    encoding="utf-8",
                )
                (d / "ap-measure-sessions.timer").write_text(
                    f"[Unit]\nDescription=measure\n[Timer]\n{cal_block}",
                    encoding="utf-8",
                )
                with self.assertRaisesRegex(AssertionError, "requires exact OnCalendar="):
                    validate_night_slice_units(d)

        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ap-measure-sessions.service").write_text(
                "[Unit]\nDescription=measure\n[Service]\nSlice=night.slice\nCPUQuota=50%\n",
                encoding="utf-8",
            )
            (d / "ap-measure-sessions.timer").write_text(
                "[Unit]\nDescription=measure\n[Timer]\nOnCalendar=*-*-* 02/4:52:10 UTC\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "must not carry CPUQuota="):
                validate_night_slice_units(d)

        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ap-second-job.service").write_text(
                "[Unit]\nDescription=second\n[Service]\nSlice=night.slice\n",
                encoding="utf-8",
            )
            (d / "ap-second-job.timer").write_text(
                "[Unit]\nDescription=second\n[Timer]\nOnCalendar=*-*-* 02/4:52:10 UTC\n",
                encoding="utf-8",
            )
            with self.assertRaisesRegex(AssertionError, "unexpected OnCalendar= format"):
                validate_night_slice_units(d)

    def test_retired_api_batch_units_absent_from_deploy(self) -> None:
        # API-key batch timers are retired from deploy/ under hold-api-key-breach-20261126
        # so ap deliver can never re-install or re-enable them.
        for name in (
            "ap-api-nightly.service",
            "ap-api-nightly.timer",
            "ap-api-weekly.service",
            "ap-api-weekly.timer",
        ):
            self.assertFalse(
                (DEPLOY_DIR / name).exists(),
                f"retired API unit still present in deploy/: {name}",
            )


if __name__ == "__main__":
    unittest.main()
