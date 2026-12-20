"""Closed-world systemd timer parity invariant (Wave 20 Bug #2 / Wave 21 PR-1b, S9).

Verifies parity across:
- `deploy/*.timer` stems (including `ont-backup`) and their backing `.service` units + schedule keys
- `crates/ap/src/deliver.rs` PG-disabled timers (`const PG_[A-Z_]*TIMER: &str = "<stem>.timer"`)
- `crates/ap/src/watch/detect.rs` `TIMERS` array and `StoreBackend::Pg` / `SqliteOnly` gating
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

PG_TIMER_RE = re.compile(r'const\s+PG_[A-Z_]*TIMER:\s*&str\s*=\s*"([a-z0-9-]+)\.timer"')
TIMERS_BLOCK_RE = re.compile(r"pub\s+const\s+TIMERS:\s*\[[^\]]+\]\s*=\s*\[(.*?)\];", re.DOTALL)
TIMER_ENTRY_RE = re.compile(r'\("([a-z0-9-]+)",\s*[0-9_]+\)')
PG_GATED_ARM_RE = re.compile(
    r'\("([a-z0-9-]+)",\s*(?:crate::deliver::)?StoreBackend::Pg\)'
)
SQLITE_ONLY_RE = re.compile(r'"([a-z0-9-]+)"[^\n;]*SqliteOnly|SqliteOnly[^\n;]*"([a-z0-9-]+)"')
SCHEDULE_KEY_RE = re.compile(r"^(?:OnCalendar|OnUnitActiveSec|OnUnitInactiveSec)=\S+", re.MULTILINE)
UNIT_KEY_RE = re.compile(r"^Unit=([^\s]+)$", re.MULTILINE)
DESC_KEY_RE = re.compile(r"^Description=\S+", re.MULTILINE)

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


def parse_deployed_timers(deploy_dir: Path) -> set[str]:
    timer_files = sorted(deploy_dir.glob("*.timer"))
    stems = {p.stem for p in timer_files}
    if not stems:
        raise AssertionError(f"no *.timer files found under {deploy_dir}")
    for tf in timer_files:
        text = tf.read_text(encoding="utf-8")
        if DESC_KEY_RE.search(text) is None:
            raise AssertionError(f"{tf.name}: missing non-empty Description=")
        if SCHEDULE_KEY_RE.search(text) is None:
            raise AssertionError(
                f"{tf.name}: missing schedule key (OnCalendar/OnUnitActiveSec/OnUnitInactiveSec)"
            )
        m = UNIT_KEY_RE.search(text)
        unit_name = m.group(1) if m else f"{tf.stem}.service"
        if not (deploy_dir / unit_name).is_file():
            raise AssertionError(f"{tf.name}: backing unit {unit_name!r} missing under {deploy_dir}")
    return stems


def parse_pg_disabled_timers(deliver_text: str) -> set[str]:
    found = set(PG_TIMER_RE.findall(deliver_text))
    if not found:
        raise AssertionError("expected >= 1 PG_*TIMER constant in deliver.rs")
    return found


def parse_watched_timers(detect_text: str) -> tuple[set[str], set[str]]:
    m = TIMERS_BLOCK_RE.search(detect_text)
    if not m:
        raise AssertionError("could not locate pub const TIMERS block in watch/detect.rs")
    watched = set(TIMER_ENTRY_RE.findall(m.group(1)))
    if not watched:
        raise AssertionError("expected >= 1 timer entry in watch/detect.rs TIMERS")

    # Timers gated out on PostgreSQL backend (either real `StoreBackend::Pg` arm or `SqliteOnly` marker).
    pg_gated = set(PG_GATED_ARM_RE.findall(detect_text))
    for a, b in SQLITE_ONLY_RE.findall(detect_text):
        pg_gated.add(a or b)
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

    # (b) Every timer both watched and PG-disabled must carry PG/SqliteOnly backend gating.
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
    def test_rejects_pg_disabled_timer_without_backend_gate(self) -> None:
        mock_detect = (
            'pub const TIMERS: [(&str, u64); 1] = [("ap-store-archive", 86_400)];\n'
        )
        with self.assertRaisesRegex(AssertionError, r"without SqliteOnly / StoreBackend::Pg gating.*ap-store-archive"):
            validate_systemd_timers(DEPLOY_DIR, self.deliver_text, mock_detect)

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
    def test_rejects_timer_missing_schedule_or_service(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            d = Path(tmp)
            (d / "ont-backup.timer").write_text("[Unit]\nDescription=backup\n[Timer]\n", encoding="utf-8")
            (d / "ont-backup.service").write_text("[Unit]\nDescription=backup\n", encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, "missing schedule key"):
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
