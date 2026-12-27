"""Wave 16 tests for deploy/ap-*.timer accuracy, UTC normalization, and disjointness."""
import configparser
import json
import math
import os
import re
import shutil
import subprocess
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEPLOY = REPO / "deploy"
FIXTURE = REPO / "tests" / "fixtures" / "timer_runtime.json"

CALENDAR_12 = (
    "ap-disk-series.timer",
    "ap-pg-dump.timer",
    "ap-storage-check.timer",
    "ap-pg-dump-hot.timer",
    "ap-watch-settings.timer",
    "ap-bypass-audit.timer",
    "ap-quota-feed.timer",
    "ap-credit-feed.timer",
    "ap-measure-sessions.timer",
    "ap-watch.timer",
    "ap-load-series.timer",
    "ap-cloud-cost.timer",
)

# Verified non-lock-sharing overlap allowlist (Design v2 §0.1 M5):
# - ap-watch.timer (5-min read-only sweep) overlaps hourly/daily jobs with zero shared locks.
# - ap-disk-series.timer (15:05–15:14) overlaps read-only/hot-dump jobs (no .dump-daily.lock).
# - ap-pg-dump.timer (17:10–17:18) uses .dump-daily.lock only; overlaps read-only bypass-audit & watch.
# - ap-load-series.timer (1-min stateless /proc sampler, 1.8s p95, zero locks) runs every minute at :40s.
OVERLAP_ALLOWLIST = {
    frozenset(("ap-watch.timer", "ap-watch-settings.timer")),
    frozenset(("ap-watch.timer", "ap-bypass-audit.timer")),
    frozenset(("ap-watch.timer", "ap-credit-feed.timer")),
    frozenset(("ap-watch.timer", "ap-measure-sessions.timer")),
    frozenset(("ap-watch.timer", "ap-disk-series.timer")),
    frozenset(("ap-watch.timer", "ap-pg-dump.timer")),
    frozenset(("ap-disk-series.timer", "ap-pg-dump-hot.timer")),
    frozenset(("ap-disk-series.timer", "ap-watch-settings.timer")),
    frozenset(("ap-disk-series.timer", "ap-bypass-audit.timer")),
    frozenset(("ap-pg-dump.timer", "ap-bypass-audit.timer")),
    # ap-cloud-cost.timer (:35:00, 32s) overlaps ap-pg-dump-hot.timer (:33:15, 110s) by 16s; zero shared locks (watch.lock vs .dump-hot.lock).
    frozenset(("ap-cloud-cost.timer", "ap-pg-dump-hot.timer")),
    *{
        frozenset(("ap-load-series.timer", other))
        for other in CALENDAR_12
        if other != "ap-load-series.timer"
    },
}


def _parse_timer(path: Path) -> configparser.ConfigParser:
    cfg = configparser.ConfigParser(interpolation=None)
    cfg.optionxform = str
    cfg.read(path, encoding="utf-8")
    return cfg


def _parse_sec(raw: str) -> int:
    raw = raw.strip()
    m = re.fullmatch(r"(\d+)(s|m|min|h)?", raw)
    if not m:
        raise AssertionError(f"unsupported systemd duration: {raw!r}")
    val = int(m.group(1))
    unit = m.group(2) or "s"
    if unit == "s":
        return val
    if unit in ("m", "min"):
        return val * 60
    return val * 3600


def _expand_day_starts(on_calendar: str) -> list[int]:
    """Return all trigger offsets in seconds within a 24h UTC day [0, 86400)."""
    m = re.fullmatch(r"\*-\*-\*\s+([0-9/,*]+):([0-9/,*]+):(\d{2})\s+UTC", on_calendar.strip())
    if not m:
        raise AssertionError(f"unexpected OnCalendar format: {on_calendar!r}")
    hour_spec, min_spec, sec_spec = m.groups()
    if hour_spec == "*":
        hours = list(range(24))
    elif "/" in hour_spec:
        start_s, step_s = hour_spec.split("/", 1)
        hours = list(range(int(start_s), 24, int(step_s)))
    else:
        hours = [int(x) for x in hour_spec.split(",")]
    if min_spec == "*":
        minutes = list(range(60))
    elif "/" in min_spec:
        start_s, step_s = min_spec.split("/", 1)
        minutes = list(range(int(start_s), 60, int(step_s)))
    else:
        minutes = [int(x) for x in min_spec.split(",")]
    sec = int(sec_spec)
    return [h * 3600 + mn * 60 + sec for h in hours for mn in minutes]


class SystemdTimersTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.runtime = json.loads(FIXTURE.read_text(encoding="utf-8"))["timers"]
        cls.timer_files = sorted(DEPLOY.glob("ap-*.timer"))

    def test_all_timer_files_have_accuracy_1s_and_explicit_utc(self):
        self.assertGreaterEqual(len(self.timer_files), 17)
        for path in self.timer_files:
            cfg = _parse_timer(path)
            self.assertIn("Timer", cfg, f"{path.name} missing [Timer]")
            timer = cfg["Timer"]
            self.assertEqual(
                timer.get("AccuracySec"),
                "1s",
                f"{path.name} must declare AccuracySec=1s",
            )
            if "OnCalendar" in timer:
                cal = timer["OnCalendar"].strip()
                self.assertTrue(
                    cal.endswith(" UTC"),
                    f"{path.name} OnCalendar must end with explicit UTC: {cal!r}",
                )

    def test_monotonic_timers_cap_randomized_delay_at_5s(self):
        for path in self.timer_files:
            timer = _parse_timer(path)["Timer"]
            if "OnCalendar" in timer:
                continue
            self.assertIn("RandomizedDelaySec", timer, f"{path.name} missing RandomizedDelaySec")
            self.assertLessEqual(
                _parse_sec(timer["RandomizedDelaySec"]),
                5,
                f"{path.name} monotonic RandomizedDelaySec must be <= 5s",
            )

    def test_systemd_analyze_calendar_normalizes_utc(self):
        sa = shutil.which("systemd-analyze")
        if sa is None:
            if os.environ.get("CI") or os.environ.get("GITHUB_ACTIONS"):
                self.fail("systemd-analyze is required on CI runners")
            self.skipTest("systemd-analyze not installed locally")
        for path in self.timer_files:
            timer = _parse_timer(path)["Timer"]
            if "OnCalendar" not in timer:
                continue
            expr = timer["OnCalendar"].strip()
            cp = subprocess.run(
                [sa, "calendar", "--iterations=3", expr],
                capture_output=True,
                text=True,
                timeout=10,
                check=False,
            )
            self.assertEqual(cp.returncode, 0, f"{path.name}: {cp.stderr or cp.stdout}")
            self.assertIn("UTC", cp.stdout, f"{path.name} normalized form must include UTC: {cp.stdout}")
            if path.name == "ap-watch.timer":
                self.assertIn("*:01/5:30 UTC", cp.stdout)

    def test_non_allowlisted_windows_are_strictly_disjoint_and_rate_bounded(self):
        windows: dict[str, list[tuple[int, int]]] = {}
        starts_non_minute: list[tuple[int, int, str]] = []
        for name in CALENDAR_12:
            timer = _parse_timer(DEPLOY / name)["Timer"]
            cal = timer["OnCalendar"].strip()
            delay = _parse_sec(timer.get("RandomizedDelaySec", "0s"))
            acc = _parse_sec(timer["AccuracySec"])
            dur = math.ceil(self.runtime[name]["p95_sec"])
            wins = []
            for s in _expand_day_starts(cal):
                end = s + delay + acc + dur
                wins.append((s, end))
                if end >= 86400:
                    wins.append((s - 86400, end - 86400))
                if name != "ap-load-series.timer":
                    starts_non_minute.append((s, s + delay + acc, name))
            windows[name] = wins

        # Check all non-allowlisted pairs across the 24h UTC day
        names = list(CALENDAR_12)
        overlaps = []
        for i, a in enumerate(names):
            for b in names[i + 1 :]:
                if frozenset((a, b)) in OVERLAP_ALLOWLIST:
                    continue
                for sa, ea in windows[a]:
                    for sb, eb in windows[b]:
                        if sa < eb and sb < ea:
                            overlaps.append((a, (sa, ea), b, (sb, eb)))
                            break
                    else:
                        continue
                    break
        self.assertEqual(overlaps, [], f"unexpected timer overlaps: {overlaps}")

        # Verify <= 2 non-minute calendar starts in any 60-second window (worst-case [s, s+delay+acc])
        for t in range(86400):
            active_timers = set()
            for lo, hi, name in starts_non_minute:
                if lo <= t < t + 60 and hi >= t:
                    active_timers.add(name)
                elif hi >= t and lo < t + 60:
                    active_timers.add(name)
            if len(active_timers) > 2:
                # Only count intervals that can truly co-fire within a single 60s window
                self.assertLessEqual(
                    len(active_timers),
                    2,
                    f"at UTC sec {t}: >2 non-minute calendar timers in 60s window: {sorted(active_timers)}",
                )


if __name__ == "__main__":
    unittest.main()
