"""Tests of deploy/ap-observatory-record.{service,timer} and repository lists (specs/ap/observatory.md R22, R29)."""
from __future__ import annotations

import json
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
DEPLOY = REPO_ROOT / "deploy"

EXPECTED_EXEC_START = (
    "ExecStart=/usr/bin/python3 -I -B "
    "/root/workspace/platforms/lifecycle-platform/scripts/ap-observatory-record "
    "run --state /var/lib/agent-platform/observatory "
    "--out /var/lib/agent-platform/observatory/record.json "
    "--timer-rest 3300 "
    "--explanations /opt/observatory/current/sources.json "
    "--levels /var/lib/agent-platform/watch/ci-levels.json"
)
EXPECTED_CONFINEMENT = (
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
)


def _lines(path: Path) -> list[str]:
    return path.read_text(encoding="utf-8").splitlines()


class ObservatoryUnitsTest(unittest.TestCase):
    # spec: specs/ap/observatory.md#R22
    # spec: specs/ap/observatory.md#R29
    def test_service_unit_matches_contract_and_pc_memory_confinement(self) -> None:
        svc = _lines(DEPLOY / "ap-observatory-record.service")
        pc_svc = _lines(DEPLOY / "ap-pc-memory.service")

        self.assertIn("[Unit]", svc)
        self.assertIn("[Service]", svc)
        self.assertIn("Type=oneshot", svc)
        self.assertIn(EXPECTED_EXEC_START, svc)
        self.assertIn("Slice=agents.slice", svc)
        self.assertIn("Nice=19", svc)
        self.assertIn("IOSchedulingClass=idle", svc)
        self.assertIn("CPUQuota=30%", svc)
        self.assertIn("MemoryMax=256M", svc)
        self.assertIn("TimeoutStartSec=240", svc)
        self.assertIn("Environment=TZ=UTC", svc)
        self.assertIn("Environment=HOME=/root", svc)
        self.assertIn("StateDirectory=agent-platform/observatory", svc)
        self.assertIn("StateDirectoryMode=0700", svc)
        self.assertIn("ReadWritePaths=/var/lib/agent-platform/observatory", svc)

        role_lines = [line for line in svc if line.startswith("Environment=ONT_ROLE=")]
        self.assertEqual(role_lines, ["Environment=ONT_ROLE=verifier"])

        path_lines = [line for line in svc if line.startswith("Environment=PATH=")]
        self.assertEqual(len(path_lines), 1)
        path_entries = path_lines[0].removeprefix("Environment=PATH=").split(":")
        self.assertIn("/root/.local/bin", path_entries)

        for line in EXPECTED_CONFINEMENT:
            self.assertIn(line, pc_svc, f"expected baseline confinement line missing in ap-pc-memory.service: {line}")
            self.assertEqual(svc.count(line), 1, f"expected exactly one {line!r} in ap-observatory-record.service")

        self.assertFalse(any(line.startswith("ProtectHome=yes") for line in svc))
        self.assertFalse(any(line.startswith("ProtectHome=tmpfs") for line in svc))

    # spec: specs/ap/observatory.md#R22
    def test_timer_unit_runs_every_five_minutes_at_minute_four_utc(self) -> None:
        tmr = _lines(DEPLOY / "ap-observatory-record.timer")
        self.assertIn("[Unit]", tmr)
        self.assertIn("[Timer]", tmr)
        self.assertIn("[Install]", tmr)
        self.assertTrue(any(line.startswith("Description=") and line.removeprefix("Description=").strip() for line in tmr))
        self.assertIn("OnCalendar=*-*-* *:04/5:00 UTC", tmr)
        self.assertIn("RandomizedDelaySec=0s", tmr)
        self.assertIn("AccuracySec=1s", tmr)
        self.assertIn("Persistent=false", tmr)
        self.assertIn("WantedBy=timers.target", tmr)

    # spec: specs/ap/observatory.md#R22
    # spec: specs/ap/observatory.md#R29
    def test_repository_lists_name_observatory_units_and_files(self) -> None:
        roles_md = (REPO_ROOT / "specs" / "ap" / "roles.md").read_text(encoding="utf-8")
        self.assertIn("`ap-observatory-record` `verifier`", roles_md)

        roles_rs = (REPO_ROOT / "crates" / "ap" / "tests" / "roles.rs").read_text(encoding="utf-8")
        self.assertIn('("ap-observatory-record", "verifier")', roles_rs)

        timers_py = (REPO_ROOT / "ci" / "test_systemd_timers.py").read_text(encoding="utf-8")
        self.assertNotIn('"ap-observatory-record":', timers_py)

        detect_rs = (REPO_ROOT / "crates" / "ap" / "src" / "watch" / "detect.rs").read_text(encoding="utf-8")
        self.assertIn('("ap-observatory-record", 300)', detect_rs)

        watch_rs = (REPO_ROOT / "crates" / "ap" / "tests" / "watch.rs").read_text(encoding="utf-8")
        self.assertIn('("ap-observatory-record", 300)', watch_rs)

        obs_md = (REPO_ROOT / "specs" / "ap" / "observatory.md").read_text(encoding="utf-8")
        self.assertIn("minute 4", obs_md)
        self.assertIn("--timer-rest 3300", obs_md)
        self.assertIn("ap watch", obs_md)
        self.assertIn("specs/ap/watch.md", obs_md)

        readme = (REPO_ROOT / "deploy" / "README.md").read_text(encoding="utf-8")
        self.assertIn("`ap-observatory-record.service`", readme)
        self.assertIn("`ap-observatory-record.timer`", readme)
        self.assertIn("`ap-observatory-record` `verifier`", readme)
        self.assertIn("OnCalendar=*-*-* *:04/5:00 UTC", readme)
        self.assertIn("--timer-rest 3300", readme)
        self.assertIn("--explanations /opt/observatory/current/sources.json", readme)
        self.assertIn("--levels /var/lib/agent-platform/watch/ci-levels.json", readme)
        self.assertIn("Undo: `systemctl disable --now ap-observatory-record.timer`", readme)

        cpu_readme = (REPO_ROOT / "host" / "deployments" / "cpu-ceiling" / "README.md").read_text(encoding="utf-8")
        self.assertIn("`ap-observatory-record.service`", cpu_readme)

        map_data = json.loads((REPO_ROOT / "map.json").read_text(encoding="utf-8"))
        comps = {c["name"]: c for c in map_data["components"]}
        self.assertIn("observatory", comps)
        obs = comps["observatory"]
        for expected in (
            "specs/ap/observatory.md",
            "schemas/observatory-record-v2.schema.json",
            "scripts/ap-observatory-record",
            "deploy/ap-observatory-record.service",
            "deploy/ap-observatory-record.timer",
        ):
            self.assertIn(expected, obs["paths"])
        self.assertIn("specs/ap/observatory.md", obs["spec"])
        self.assertIn("ci/test_observatory_record.py", obs["tests"])
        self.assertIn("ci/test_observatory_units.py", obs["tests"])


if __name__ == "__main__":
    unittest.main()
