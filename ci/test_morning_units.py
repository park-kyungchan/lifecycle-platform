"""Tests of deploy/ap-morning.{service,timer} and the timer list (specs/ap/morning.md R1)."""
from __future__ import annotations

import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DEPLOY = REPO / "deploy"
DETECT_RS = REPO / "crates" / "ap" / "src" / "watch" / "detect.rs"

EXPECTED_UNIT = (
    "After=network-online.target",
    "Wants=network-online.target",
    "StartLimitIntervalSec=2400",
    "StartLimitBurst=4",
)

EXPECTED_SERVICE = (
    "Type=oneshot",
    "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-morning --send",
    "Restart=on-failure",
    "RestartSec=120",
    "RestartPreventExitStatus=2 3",
    "Slice=agents.slice",
    "Nice=5",
    "CPUQuota=50%",
    "MemoryMax=256M",
    "TimeoutStartSec=360",
    "UMask=0077",
    "Environment=TZ=UTC",
    "Environment=HOME=/root",
    "Environment=PATH=/root/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    "Environment=ONT_ROLE=verifier",
    "StateDirectory=agent-platform/morning",
    "StateDirectoryMode=0700",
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
    "ProtectSystem=strict",
    "ProtectHome=read-only",
    "ReadWritePaths=/var/lib/agent-platform/morning",
)


def _sections(path: Path) -> dict[str, list[str]]:
    out: dict[str, list[str]] = {}
    current = ""
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1]
            out.setdefault(current, [])
        else:
            out.setdefault(current, []).append(line)
    return out


class MorningUnitsTest(unittest.TestCase):
    # spec: specs/ap/morning.md#R1
    def test_service_contract_and_confinement(self) -> None:
        sections = _sections(DEPLOY / "ap-morning.service")
        unit = sections.get("Unit", [])
        svc = sections.get("Service", [])
        for line in EXPECTED_UNIT:
            self.assertEqual(unit.count(line), 1, f"expected once in [Unit]: {line}")
        for line in EXPECTED_SERVICE:
            self.assertEqual(svc.count(line), 1, f"expected once in [Service]: {line}")
        role_lines = [line for line in svc if line.startswith("Environment=ONT_ROLE=")]
        self.assertEqual(role_lines, ["Environment=ONT_ROLE=verifier"])
        # The limit holds only if every try fits in its window, also when each runs into its timeout.
        value = {k: int(v) for k, _, v in (line.partition("=") for line in unit + svc) if v.isdigit()}
        self.assertGreater(value["StartLimitIntervalSec"], value["StartLimitBurst"] * (value["TimeoutStartSec"] + value["RestartSec"]))
        restart_prevent = [line for line in svc if line.startswith("RestartPreventExitStatus=")]
        self.assertEqual(restart_prevent, ["RestartPreventExitStatus=2 3"])

    # spec: specs/ap/morning.md#R1
    def test_timer_runs_daily_at_22_utc_without_random_delay(self) -> None:
        sections = _sections(DEPLOY / "ap-morning.timer")
        timer = sections.get("Timer", [])
        install = sections.get("Install", [])
        for line in ("OnCalendar=*-*-* 22:00:00 UTC", "AccuracySec=1s", "Persistent=true"):
            self.assertEqual(timer.count(line), 1, f"expected once in [Timer]: {line}")
        self.assertFalse(any(line.startswith("RandomizedDelaySec") for line in timer))
        self.assertEqual(install, ["WantedBy=timers.target"])

    # spec: specs/ap/morning.md#R1
    def test_watch_detect_lists_morning_timer(self) -> None:
        detect_rs = DETECT_RS.read_text(encoding="utf-8")
        self.assertIn('("ap-morning", 86_400)', detect_rs)


if __name__ == "__main__":
    unittest.main()
