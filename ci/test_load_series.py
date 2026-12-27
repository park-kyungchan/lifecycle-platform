"""Tests of scripts/ap-load-series and deploy/ap-load-series.{service,timer} (specs/ap/measure.md R28).

Scratch directories only; the host's load and the commands of the `tailnet` member are faked through main()'s
`host`, `now` and `run_cmd` parameters. The command-line tests read the real load of the machine running them, write
only under a scratch directory and run with a PATH of one empty scratch directory, so no test runs the real
`tailscale` or `ss` or reads the host's sockets.
"""
import datetime as dt
import importlib.machinery
import importlib.util
import json
import os
import shutil
import stat
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO_ROOT = Path(__file__).resolve().parent.parent
SCRIPT = REPO_ROOT / "scripts" / "ap-load-series"
DEPLOY_DIR = REPO_ROOT / "deploy"
DEPLOY_README = DEPLOY_DIR / "README.md"


def load_module():
    loader = importlib.machinery.SourceFileLoader("ap_load_series_under_test", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


MOD = load_module()
NOW = dt.datetime(2026, 12, 14, 12, 0, 0, tzinfo=dt.timezone.utc)


def at(t: dt.datetime) -> str:
    return t.strftime("%Y-%m-%dT%H:%M:%SZ")


TS_JSON = json.dumps(
    {
        "Peer": {
            "k1": {"HostName": "ap-stages", "TailscaleIPs": ["100.64.0.2"]},
            "k2": {"HostName": "ap-checks", "TailscaleIPs": ["fd7a:115c:a1e0::3"]},
        }
    }
)
LISTEN_OUT = "LISTEN 0 128 100.64.0.1:7432 0.0.0.0:*\n"
ESTAB_OUT = "\n".join(
    [
        "ESTAB 0 0 100.64.0.1:7432 100.64.0.2:41000",
        "\t cubic bytes_acked:120 bytes_received:45",
        "ESTAB 0 0 100.64.0.1:7432 100.64.0.2:41001",
        "\t cubic bytes_acked:80 bytes_received:55",
        "ESTAB 0 0 [fd7a:115c:a1e0::1]:51000 [fd7a:115c:a1e0::3]:22",
        "\t cubic bytes_acked:300 bytes_received:100",
        "ESTAB 0 0 127.0.0.1:7432 127.0.0.1:41002",
        "\t cubic bytes_acked:999 bytes_received:999",
    ]
)
TAILNET = [
    {"peer": "ap-checks", "port": 51000, "opened_by": "vps", "bytes_in": 100, "bytes_out": 300, "sockets": 1, "new": 1},
    {"peer": "ap-stages", "port": 7432, "opened_by": "peer", "bytes_in": 100, "bytes_out": 200, "sockets": 2, "new": 2},
]


def fake_cmd(cmd: list[str], timeout: float = 5.0) -> str:
    """The answers of `tailscale status --json`, `ss -tlnH` and `ss -tinH` for a host with three tailnet sockets."""
    if cmd[:2] == ["tailscale", "status"]:
        return TS_JSON
    if cmd == ["ss", "-tlnH"]:
        return LISTEN_OUT
    if cmd == ["ss", "-tinH"]:
        return ESTAB_OUT
    raise AssertionError(f"unexpected cmd: {cmd}")


def no_tailnet_cmd(cmd: list[str], timeout: float = 5.0) -> str:
    """A host without tailscale: every command fails, so the `tailnet` member is null."""
    raise OSError(f"{cmd[0]} not run in a test")


def line(t: dt.datetime, load1: float = 0.5) -> str:
    return json.dumps({"at": at(t), "load1": load1, "cpus": 2}, separators=(",", ":")) + "\n"


class Base(unittest.TestCase):
    def setUp(self) -> None:
        self.tmp = Path(tempfile.mkdtemp(prefix="test-load-series-"))
        self.out = self.tmp / "measure" / "load.jsonl"
        self.slice_cgroup = self.tmp / "absent-agents.slice"

    def tearDown(self) -> None:
        shutil.rmtree(self.tmp, ignore_errors=True)

    def run_main(
        self,
        now: dt.datetime = NOW,
        host=lambda: (0.73, 2),
        slice_cgroup: Path | None = None,
        run_cmd=no_tailnet_cmd,
    ) -> int:
        cg = self.slice_cgroup if slice_cgroup is None else slice_cgroup
        return MOD.main(["--output", str(self.out), "--slice-cgroup", str(cg)], now=now, host=host, run_cmd=run_cmd)

    def lines(self) -> list[dict]:
        return [json.loads(x) for x in self.out.read_text(encoding="utf-8").splitlines()]


# spec: specs/ap/measure.md#R28
class TestAppend(Base):
    def test_appends_one_line_of_four_members_and_creates_the_file_owner_only(self) -> None:
        self.assertEqual(self.run_main(), 0)
        rows = self.lines()
        self.assertEqual(len(rows), 1)
        self.assertEqual({k: v for k, v in rows[0].items() if k != "tailnet"}, {"at": "2026-12-14T12:00:00Z", "load1": 0.73, "cpus": 2, "agents_slice": None})
        self.assertIn("tailnet", rows[0])
        self.assertEqual(stat.S_IMODE(self.out.stat().st_mode), 0o600)
        self.assertEqual(self.run_main(NOW + dt.timedelta(minutes=1), host=lambda: (1.9, 2)), 0)
        self.assertEqual(
            [{k: v for k, v in r.items() if k != "tailnet"} for r in self.lines()],
            [
                {"at": "2026-12-14T12:00:00Z", "load1": 0.73, "cpus": 2, "agents_slice": None},
                {"at": "2026-12-14T12:01:00Z", "load1": 1.9, "cpus": 2, "agents_slice": None},
            ],
        )

    def test_main_writes_the_tailnet_member_from_its_run_cmd(self) -> None:
        calls: list[list[str]] = []

        def recording_cmd(cmd: list[str], timeout: float = 5.0) -> str:
            calls.append(list(cmd))
            return fake_cmd(cmd, timeout)

        self.assertEqual(self.run_main(run_cmd=recording_cmd), 0)
        (row,) = self.lines()
        self.assertEqual(row["tailnet"], TAILNET)
        self.assertEqual(calls, [["tailscale", "status", "--json"], ["ss", "-tlnH"], ["ss", "-tinH"]])
        state = self.out.parent / ".load.jsonl.tailnet-state.json"
        self.assertEqual(stat.S_IMODE(state.stat().st_mode), 0o600)

    def test_reads_agents_slice_memory_when_cgroup_dir_exists(self) -> None:
        cg = self.tmp / "agents.slice"
        cg.mkdir()
        (cg / "memory.current").write_text("4294967296\n", encoding="utf-8")
        (cg / "memory.stat").write_text("anon 3000000000\nfile 1200000000\nkernel 94967296\n", encoding="utf-8")
        (cg / "memory.events").write_text("low 0\nhigh 7\nmax 0\noom 0\n", encoding="utf-8")
        self.assertEqual(self.run_main(slice_cgroup=cg), 0)
        self.assertEqual(
            [{k: v for k, v in r.items() if k != "tailnet"} for r in self.lines()],
            [
                {
                    "at": "2026-12-14T12:00:00Z",
                    "load1": 0.73,
                    "cpus": 2,
                    "agents_slice": {
                        "current_bytes": 4294967296,
                        "anon_bytes": 3000000000,
                        "file_bytes": 1200000000,
                        "high_events": 7,
                        "kernel_bytes": 94967296,
                    },
                }
            ],
        )

    def test_reads_agents_slice_memory_without_kernel_key(self) -> None:
        cg = self.tmp / "agents-no-kernel.slice"
        cg.mkdir()
        (cg / "memory.current").write_text("4294967296\n", encoding="utf-8")
        (cg / "memory.stat").write_text("anon 3000000000\nfile 1200000000\n", encoding="utf-8")
        (cg / "memory.events").write_text("low 0\nhigh 7\nmax 0\noom 0\n", encoding="utf-8")
        self.assertEqual(self.run_main(slice_cgroup=cg), 0)
        self.assertEqual(
            [{k: v for k, v in r.items() if k != "tailnet"} for r in self.lines()],
            [
                {
                    "at": "2026-12-14T12:00:00Z",
                    "load1": 0.73,
                    "cpus": 2,
                    "agents_slice": {
                        "current_bytes": 4294967296,
                        "anon_bytes": 3000000000,
                        "file_bytes": 1200000000,
                        "high_events": 7,
                    },
                }
            ],
        )

    def test_an_existing_file_keeps_its_mode(self) -> None:
        self.out.parent.mkdir()
        self.out.write_text(line(NOW - dt.timedelta(minutes=1)), encoding="utf-8")
        os.chmod(self.out, 0o640)
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(stat.S_IMODE(self.out.stat().st_mode), 0o640)
        self.assertEqual(len(self.lines()), 2)

    def test_writes_nothing_but_its_output_file(self) -> None:
        self.assertEqual(self.run_main(), 0)
        names = {p.name for p in self.tmp.rglob("*")}
        self.assertTrue({"load.jsonl", "measure"} <= names)
        self.assertLessEqual(names, {"load.jsonl", ".load.jsonl.tailnet-state.json", "measure"})

    def test_the_utc_second_of_a_local_time(self) -> None:
        local = NOW.astimezone(dt.timezone(dt.timedelta(hours=9)))
        self.assertEqual(MOD.record(local, 1.0, 4)["at"], "2026-12-14T12:00:00Z")

    def test_a_host_read_failure_is_one_line_and_exit_1(self) -> None:
        def broken():
            raise OSError("no loadavg")

        self.assertEqual(self.run_main(host=broken), 1)
        self.assertFalse(self.out.exists())

    def test_the_real_host_reading(self) -> None:
        load1, cpus = MOD.read_host()
        self.assertIsInstance(load1, float)
        self.assertIsInstance(cpus, int)
        self.assertGreaterEqual(cpus, 1)


class TestCommandLine(Base):
    def cli(self, *args: str) -> subprocess.CompletedProcess:
        # A PATH of one empty directory: the script finds neither `tailscale` nor `ss`, so its `tailnet` is null.
        empty_bin = self.tmp / "empty-bin"
        empty_bin.mkdir(exist_ok=True)
        env = {"PATH": str(empty_bin), "LANG": "C.UTF-8"}
        return subprocess.run(
            [sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True, check=False, env=env
        )

    def test_appends_and_exits_0_with_nothing_on_stdout(self) -> None:
        proc = self.cli("--output", str(self.out), "--slice-cgroup", str(self.slice_cgroup))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(proc.stdout, "")
        (row,) = self.lines()
        self.assertEqual(set(row), {"at", "load1", "cpus", "agents_slice", "tailnet"})
        self.assertRegex(row["at"], r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\dZ$")
        self.assertIsInstance(row["load1"], (int, float))
        self.assertIsInstance(row["cpus"], int)
        self.assertIsNone(row["agents_slice"])
        self.assertIsNone(row["tailnet"])

    def test_existing_malformed_slice_cgroup_is_one_line_on_stderr_and_exit_1(self) -> None:
        cases = [
            ("missing_files", {}),
            ("missing_stat_key", {"memory.current": "100\n", "memory.stat": "anon 50\n", "memory.events": "high 0\n"}),
            ("missing_event_key", {"memory.current": "100\n", "memory.stat": "anon 50\nfile 50\n", "memory.events": "low 0\n"}),
            ("bad_int", {"memory.current": "not-an-int\n", "memory.stat": "anon 50\nfile 50\n", "memory.events": "high 0\n"}),
            ("bad_kernel_int", {"memory.current": "100\n", "memory.stat": "anon 50\nfile 50\nkernel bad\n", "memory.events": "high 0\n"}),
        ]
        for name, files in cases:
            cg = self.tmp / f"bad-{name}"
            cg.mkdir()
            for fname, body in files.items():
                (cg / fname).write_text(body, encoding="utf-8")
            proc = self.cli("--output", str(self.out), "--slice-cgroup", str(cg))
            self.assertEqual(proc.returncode, 1, name)
            self.assertEqual(proc.stdout, "", name)
            self.assertEqual(len(proc.stderr.splitlines()), 1, (name, proc.stderr))
            self.assertTrue(proc.stderr.startswith("error: "), (name, proc.stderr))
        self.assertFalse(self.out.exists())

    def test_an_unwritable_path_is_one_line_on_stderr_and_exit_1(self) -> None:
        blocker = self.tmp / "file"
        blocker.write_text("", encoding="utf-8")
        for target in (blocker / "load.jsonl", self.tmp):
            proc = self.cli("--output", str(target))
            self.assertEqual(proc.returncode, 1)
            self.assertEqual(proc.stdout, "")
            self.assertEqual(len(proc.stderr.splitlines()), 1, proc.stderr)
            self.assertTrue(proc.stderr.startswith("error: "), proc.stderr)


class TestRetention(Base):
    def seed(self, start: dt.datetime, end: dt.datetime, step: dt.timedelta, head: str = "") -> None:
        self.out.parent.mkdir(exist_ok=True)
        rows = [head]
        t = start
        while t <= end:
            rows.append(line(t))
            t += step
        self.out.write_text("".join(rows), encoding="utf-8")
        os.chmod(self.out, 0o600)

    def test_no_rewrite_while_the_oldest_line_is_31_days_old_or_newer(self) -> None:
        self.seed(NOW - dt.timedelta(days=31), NOW - dt.timedelta(hours=1), dt.timedelta(hours=1))
        before = self.out.stat().st_ino
        count = len(self.lines())
        self.assertEqual(self.run_main(), 0)
        self.assertEqual(self.out.stat().st_ino, before)
        self.assertEqual(len(self.lines()), count + 1)

    def test_a_due_rewrite_drops_every_line_older_than_30_days_by_rename(self) -> None:
        self.seed(
            NOW - dt.timedelta(days=32),
            NOW - dt.timedelta(minutes=1),
            dt.timedelta(hours=1),
            head="not json\n",
        )
        before = self.out.stat().st_ino
        self.assertEqual(self.run_main(), 0)
        self.assertNotEqual(self.out.stat().st_ino, before)
        self.assertEqual(stat.S_IMODE(self.out.stat().st_mode), 0o600)
        text = self.out.read_text(encoding="utf-8").splitlines()
        self.assertEqual(text[0], "not json")
        kept = [json.loads(x) for x in text[1:]]
        cutoff = at(NOW - dt.timedelta(days=30))
        self.assertTrue(all(r["at"] >= cutoff for r in kept))
        self.assertEqual(kept[0]["at"], cutoff)
        self.assertEqual({k: v for k, v in kept[-1].items() if k != "tailnet"}, {"at": at(NOW), "load1": 0.73, "cpus": 2, "agents_slice": None})
        names = {p.name for p in self.out.parent.iterdir()}
        self.assertIn("load.jsonl", names)
        self.assertLessEqual(names, {"load.jsonl", ".load.jsonl.tailnet-state.json"})

    def test_at_most_one_rewrite_a_day_over_minutely_runs(self) -> None:
        start = NOW - dt.timedelta(days=31, hours=2)
        self.seed(start, NOW - dt.timedelta(minutes=10), dt.timedelta(minutes=10))
        rewrites = []
        inode = self.out.stat().st_ino
        t = NOW
        end = NOW + dt.timedelta(days=3)
        while t < end:
            self.assertEqual(self.run_main(t), 0)
            ino = self.out.stat().st_ino
            if ino != inode:
                rewrites.append(t)
                inode = ino
            t += dt.timedelta(minutes=10)
        self.assertGreaterEqual(len(rewrites), 3)
        for a, b in zip(rewrites, rewrites[1:]):
            self.assertGreaterEqual(b - a, dt.timedelta(days=1))
        oldest = dt.datetime.strptime(self.lines()[0]["at"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=dt.timezone.utc)
        self.assertLessEqual(end - oldest, dt.timedelta(days=31, minutes=10))

    def test_a_failed_rewrite_keeps_the_old_file_with_the_new_line(self) -> None:
        self.seed(NOW - dt.timedelta(days=32), NOW - dt.timedelta(days=1), dt.timedelta(days=1))
        count = len(self.lines())
        stale = self.out.parent / f".load.jsonl.{os.getpid()}.tmp"
        stale.write_text("", encoding="utf-8")
        self.assertEqual(self.run_main(), 1)
        self.assertEqual(len(self.lines()), count + 1)
        stale.unlink()
        self.assertEqual(self.run_main(NOW + dt.timedelta(minutes=1)), 0)
        self.assertEqual(self.lines()[0]["at"], at(NOW - dt.timedelta(days=29)))


class TestUnitsAndDocs(unittest.TestCase):
    def units(self, name: str) -> tuple[str, str]:
        return (
            (DEPLOY_DIR / f"{name}.service").read_text(encoding="utf-8"),
            (DEPLOY_DIR / f"{name}.timer").read_text(encoding="utf-8"),
        )

    @staticmethod
    def value(text: str, key: str) -> list[str]:
        return [x.split("=", 1)[1] for x in text.splitlines() if x.startswith(key + "=")]

    def test_the_units_run_every_minute_in_the_slice_and_niceness_of_the_disk_series(self) -> None:
        svc, tmr = self.units("ap-load-series")
        disk, _ = self.units("ap-disk-series")
        self.assertIn(
            "ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-load-series"
            " --output /var/lib/agent-platform/measure/load.jsonl",
            svc.splitlines(),
        )
        self.assertEqual(self.value(svc, "Type"), ["oneshot"])
        self.assertEqual(self.value(svc, "Slice"), ["agents.slice"], "Slice")
        self.assertEqual(self.value(svc, "Nice"), ["19"], "Nice")
        self.assertEqual(self.value(svc, "Nice"), self.value(disk, "Nice"), "Nice")
        self.assertNotIn("Environment=ONT_ROLE=", svc)
        self.assertEqual(self.value(tmr, "OnCalendar"), ["*-*-* *:*:40 UTC"])
        self.assertEqual(self.value(tmr, "WantedBy"), ["timers.target"])
        self.assertEqual(self.value(tmr, "Persistent"), ["false"])
        timeout = int(self.value(svc, "TimeoutStartSec")[0])
        self.assertLess(timeout, 60)

    def test_the_readme_documents_the_series(self) -> None:
        text = DEPLOY_README.read_text(encoding="utf-8")
        self.assertIn("ap-load-series.service", text)
        self.assertIn("ap-load-series.timer", text)
        self.assertIn("/var/lib/agent-platform/measure/load.jsonl", text)
        self.assertIn("## Minute load series", text)


class TailnetFlowTests(unittest.TestCase):
    """measure.md#R28: tailnet socket counters in ap-load-series."""

    def test_tailnet_aggregates_sockets_and_tracks_new(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            out_path = os.path.join(tmp, "load.jsonl")
            first = MOD.read_tailnet(out_path, run_cmd=fake_cmd)
            self.assertEqual(first, TAILNET)
            second = MOD.read_tailnet(out_path, run_cmd=fake_cmd)
            self.assertEqual(second[0]["new"], 0)
            self.assertEqual(second[1]["new"], 0)

    def test_tailnet_is_null_when_ss_or_tailscale_fails(self) -> None:
        mod = MOD

        def failing_cmd(cmd: list[str], timeout: float = 5.0) -> str:
            raise OSError("no tailscale")

        with tempfile.TemporaryDirectory() as tmp:
            out_path = os.path.join(tmp, "load.jsonl")
            self.assertIsNone(mod.read_tailnet(out_path, run_cmd=failing_cmd))


if __name__ == "__main__":
    unittest.main()
