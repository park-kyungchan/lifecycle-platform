"""Tests of scripts/ap-census, host/programs.json places, and deploy/ap-place.service (specs/ap/census.md)."""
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
from unittest import mock

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "scripts" / "ap-census"
PROGRAMS_REL = f"{REPO}/host/programs.json".lstrip("/")
DEPLOY_REL = f"{REPO}/deploy".lstrip("/")
DAY = 86400


def load_census():
    loader = importlib.machinery.SourceFileLoader("ap_census", str(SCRIPT))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    loader.exec_module(mod)
    return mod


def make_files(directory: Path, count: int, mtime: float, size: int = 1) -> None:
    directory.mkdir(parents=True, exist_ok=True)
    data = b"x" * size
    for i in range(count):
        p = directory / f"f{i}"
        p.write_bytes(data)
        os.utime(p, (mtime, mtime))


class CensusTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-census-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.root = self.tmp / "root"
        self.bin = self.tmp / "bin"
        self.state = self.root / "var/lib/agent-platform/place"
        for d in ("root", "opt", "etc/systemd/system", "var/lib/agent-platform", "var/backups", "root/workspace/work", "root/workspace/platforms"):
            (self.root / d).mkdir(parents=True)
        self.bin.mkdir()
        (self.root / PROGRAMS_REL).parent.mkdir(parents=True, exist_ok=True)
        (self.root / DEPLOY_REL).mkdir(parents=True, exist_ok=True)
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": ["/root/workspace/work/lead"],
             "intent": "host", "repositories": [], "data": "none", "copy": "open", "places": []},
            {"name": "academy", "directory": "/root/workspace/work/academy", "also": [],
             "intent": "academy", "repositories": [], "data": "pupils", "copy": "private"},
        ])
        self.write_private([])
        (self.root / "root/workspace/work/host").mkdir(parents=True, exist_ok=True)
        (self.root / "root/workspace/work/academy").mkdir(parents=True, exist_ok=True)
        # Default fake dpkg owns nothing and records calls so we can verify batching.
        self.dpkg_log = self.tmp / "dpkg.log"
        self.set_dpkg([])
        # A file made now has a ctime of now. With "now" 100 days ahead, the mtime that a test sets is the later of the two.
        import time
        self.now = time.time() + 100 * DAY
        self.env = {
            "PATH": f"{self.bin}:{os.environ['PATH']}",
            "HOME": str(self.tmp),
            "AP_SHELF_ROOT": str(self.root),
            "AP_CENSUS_NOW": str(self.now),
        }

    def write_programs(self, rows):
        (self.root / PROGRAMS_REL).write_text(json.dumps(rows), encoding="utf-8")

    def set_dpkg(self, owned_paths):
        owned = "\n".join(f"pkg: {p}" for p in owned_paths)
        script = f"""#!/bin/sh
echo "CALL $#" >> "{self.dpkg_log}"
cat <<'E'
{owned}
E
exit 1
"""
        dpkg = self.bin / "dpkg"
        dpkg.write_text(script, encoding="utf-8")
        dpkg.chmod(0o755)

    def run_it(self, *args, now=None):
        env = dict(self.env)
        if now is not None:
            env["AP_CENSUS_NOW"] = str(now)
        return subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True, env=env, cwd=self.tmp)

    def read_census(self):
        return json.loads((self.state / "census.json").read_text(encoding="utf-8"))

    def snapshot_tree(self):
        out = {}
        for d, ds, fs in os.walk(self.root):
            ds.sort()
            fs.sort()
            rel_d = os.path.relpath(d, self.root)
            out[rel_d] = (list(ds), list(fs))
        return out

    # Case 1
    # spec: specs/ap/census.md#R1
    # spec: specs/ap/census.md#R2
    # spec: specs/ap/census.md#R3
    def test_case1_new_name_appears_and_keeps_since(self):
        r1 = self.run_it("pass", now=self.now)
        self.assertEqual(r1.returncode, 0, r1.stderr)
        mode = stat.S_IMODE(os.lstat(self.state / "census.json").st_mode)
        self.assertEqual(mode, 0o600)
        d1 = self.read_census()
        self.assertEqual([r for r in d1["rows"] if r["kind"] == "new"], [])

        (self.root / "var/lib/neverheard").mkdir()
        r2 = self.run_it("pass", now=self.now + DAY)
        self.assertEqual(r2.returncode, 0, r2.stderr)
        d2 = self.read_census()
        new2 = [r for r in d2["rows"] if r["kind"] == "new"]
        self.assertEqual([r["path"] for r in new2], ["/var/lib/neverheard"])
        since2 = new2[0]["since"]

        r3 = self.run_it("pass", now=self.now + 2 * DAY)
        self.assertEqual(r3.returncode, 0, r3.stderr)
        d3 = self.read_census()
        new3 = [r for r in d3["rows"] if r["kind"] == "new"]
        self.assertEqual([(r["path"], r["since"]) for r in new3], [("/var/lib/neverheard", since2)])

    # Case 2
    # spec: specs/ap/census.md#R3
    def test_case2_first_pass_counts_40_unowned_in_one_row(self):
        for i in range(40):
            (self.root / f"opt/item-{i:02d}").mkdir()
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        d = self.read_census()
        fd_rows = [x for x in d["rows"] if x["kind"] == "first_day"]
        new_rows = [x for x in d["rows"] if x["kind"] == "new"]
        self.assertEqual(len(fd_rows), 1)
        self.assertEqual(len(new_rows), 0)
        self.assertGreaterEqual(len(d["first_day"]), 40)
        self.assertEqual(fd_rows[0]["files"], len(d["first_day"]))
        # Vanished item leaves first_day; returning item becomes new.
        gone = self.root / "opt/item-00"
        gone.rmdir()
        self.assertEqual(self.run_it("pass", now=self.now + DAY).returncode, 0)
        self.assertNotIn("/opt/item-00", self.read_census()["first_day"])
        gone.mkdir()
        self.assertEqual(self.run_it("pass", now=self.now + 2 * DAY).returncode, 0)
        self.assertIn("/opt/item-00", [x["path"] for x in self.read_census()["rows"] if x["kind"] == "new"])

    # Case 3
    # spec: specs/ap/census.md#R2
    def test_case3_newthing_below_listed_parent_is_named(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [],
             "intent": "host", "repositories": [], "data": "none", "copy": "open",
             "places": [{"at": "/var/lib/agent-platform/reviews", "ends": "ap-shelf, 7 days"}]},
        ])
        (self.root / "var/lib/agent-platform/reviews").mkdir()
        self.assertEqual(self.run_it("pass").returncode, 0)
        (self.root / "var/lib/agent-platform/newthing").mkdir()
        self.assertEqual(self.run_it("pass", now=self.now + DAY).returncode, 0)
        new_paths = [r["path"] for r in self.read_census()["rows"] if r["kind"] == "new"]
        self.assertEqual(new_paths, ["/var/lib/agent-platform/newthing"])

    # Case 4
    # spec: specs/ap/census.md#R2
    def test_case4_deploy_unit_owned_unknown_unit_new_and_dpkg_batched(self):
        (self.root / DEPLOY_REL / "foo.timer").write_text("[Timer]\nOnCalendar=daily\n", encoding="utf-8")
        self.set_dpkg(["/opt/from-dpkg"])
        (self.root / "opt/from-dpkg").mkdir()
        self.assertEqual(self.run_it("pass").returncode, 0)
        (self.root / "etc/systemd/system/foo.timer").write_text("", encoding="utf-8")
        (self.root / "etc/systemd/system/foo.timer.d").mkdir()
        (self.root / "etc/systemd/system/bar.service").write_text("", encoding="utf-8")
        self.assertEqual(self.run_it("pass", now=self.now + DAY).returncode, 0)
        d = self.read_census()
        new_paths = [r["path"] for r in d["rows"] if r["kind"] == "new"]
        self.assertEqual(new_paths, ["/etc/systemd/system/bar.service"])
        self.assertNotIn("/opt/from-dpkg", d["first_day"])
        # Verify dpkg was called in batches (far fewer calls than candidate names).
        calls = self.dpkg_log.read_text(encoding="utf-8").splitlines()
        self.assertLessEqual(len(calls), 2)

    # spec: specs/ap/census.md#R2
    # spec: specs/ap/census.md#R4
    def test_archive_program_outcomes_are_owned_and_still_checked_for_rising_stock(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [],
             "intent": "host", "repositories": [], "data": "none", "copy": "open", "places": []},
            {"name": "academy", "directory": "/root/workspace/work/academy", "also": [],
             "intent": "academy", "repositories": [], "data": "pupils", "copy": "private"},
            {"name": "learning", "directory": "/root/workspace/work/learning", "also": [],
             "intent": "learning", "repositories": [], "data": "owner", "copy": "private"},
        ])
        archive = self.root / "root/workspace/archive"
        for rel in ("host-x", "academy-y", "learning", "hostile-thing", "foo-bar"):
            (archive / rel).mkdir(parents=True)
        (archive / "moves.tsv").write_text("", encoding="utf-8")
        (archive / "host-notes.txt").write_text("", encoding="utf-8")
        (archive / "host-link").symlink_to(archive / "host-x")
        (self.root / "opt/host-x").mkdir(parents=True)
        make_files(archive / "host-x", 400, self.now - 5 * DAY)
        r1 = self.run_it("pass", now=self.now)
        self.assertEqual(r1.returncode, 0, r1.stderr)
        d1 = self.read_census()
        owned = ["/root/workspace/archive/host-x", "/root/workspace/archive/academy-y", "/root/workspace/archive/academy", "/root/workspace/archive/learning"]
        unowned = ["/root/workspace/archive/hostile-thing", "/root/workspace/archive/foo-bar", "/root/workspace/archive/moves.tsv", "/root/workspace/archive/host-notes.txt", "/root/workspace/archive/host-link", "/opt/host-x"]
        for p in owned:
            self.assertNotIn(p, d1["first_day"])
        for p in unowned:
            self.assertIn(p, d1["first_day"])
        self.assertEqual([x["path"] for x in d1["rows"] if x["kind"] == "rises"], ["/root/workspace/archive/host-x"])

        # Same check on a later pass: owned outcomes stay out of `new`, unowned ones added later become `new`.
        for rel in ("host-z", "academy-w", "learning-u", "hostile-other", "foo-baz"):
            (archive / rel).mkdir()
        (self.root / "opt/host-z").mkdir()
        r2 = self.run_it("pass", now=self.now + DAY)
        self.assertEqual(r2.returncode, 0, r2.stderr)
        d2 = self.read_census()
        new_paths = [x["path"] for x in d2["rows"] if x["kind"] == "new"]
        self.assertEqual(new_paths, ["/opt/host-z", "/root/workspace/archive/foo-baz", "/root/workspace/archive/hostile-other"])
        for p in ("/root/workspace/archive/host-z", "/root/workspace/archive/academy-w", "/root/workspace/archive/academy", "/root/workspace/archive/learning-u"):
            self.assertNotIn(p, d2["first_day"])
        self.assertEqual([x["path"] for x in d2["rows"] if x["kind"] == "rises"], ["/root/workspace/archive/host-x"])

    # Case 5
    # spec: specs/ap/census.md#R4
    def test_case5_dated_folders_name_parent_only(self):
        parent = self.root / "var/lib/dated"
        for i in range(25):
            make_files(parent / f"d{i:02d}", 50, self.now - i * DAY)
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        rises = [x for x in self.read_census()["rows"] if x["kind"] == "rises"]
        self.assertEqual([x["path"] for x in rises], ["/var/lib/dated"])
        self.assertEqual(rises[0]["rise"], 350)

    # spec: specs/ap/census.md#R4
    def test_scattered_risers_name_themselves_and_not_the_root_above_them(self):
        for n in ("a", "b", "c", "d", "e"):  # wholly new, but directly below a listed parent: five stocks, not one
            make_files(self.root / "var/lib" / n, 400, self.now - 5 * DAY)
        for i in range(7):  # a big folder a day: the folder above them is the stock
            make_files(self.root / "var/lib/daily" / f"d{i}", 400, self.now - (3.5 + i) * DAY)
        for i in range(40):  # many small ones: only their parent rises
            make_files(self.root / "var/lib/small/x" / f"s{i}", 10, self.now - 5 * DAY)
        make_files(self.root / "var/lib/small/y", 300, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        rises = {x["path"]: x["rise"] for x in self.read_census()["rows"] if x["kind"] == "rises"}
        self.assertEqual(rises, {**{f"/var/lib/{n}": 400 for n in "abcde"}, "/var/lib/daily": 2800, "/var/lib/small/x": 400, "/var/lib/small/y": 300})

    # Case 6
    # spec: specs/ap/census.md#R4
    # spec: specs/ap/census.md#R6
    def test_case6_old_static_not_named_kept_until_20pct_drop(self):
        d = self.root / "var/lib/static"
        make_files(d, 5000, self.now - 30 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual([x for x in self.read_census()["rows"] if x["kind"] == "rises"], [])

        # Pretend it was named yesterday with 5000 old files.
        cur = self.read_census()
        cur["rows"].append({"kind": "rises", "path": "/var/lib/static", "program": None, "ends": None,
                            "files": 5000, "rise": 350, "mb": 0.0, "since": "2026-12-30", "why": "old files rose"})
        (self.state / "census.json").write_text(json.dumps(cur), encoding="utf-8")
        self.assertEqual(self.run_it("pass", now=self.now + DAY).returncode, 0)
        self.assertEqual([x["path"] for x in self.read_census()["rows"] if x["kind"] == "rises"], ["/var/lib/static"])

        # Remove 1500 files (30% drop -> 3500 left): must no longer be named.
        for i in range(1500):
            (d / f"f{i}").unlink()
        self.assertEqual(self.run_it("pass", now=self.now + 2 * DAY).returncode, 0)
        self.assertEqual([x for x in self.read_census()["rows"] if x["kind"] == "rises"], [])

    # Case 7
    # spec: specs/ap/census.md#R4
    def test_case7_young_churn_not_named(self):
        d = self.root / "var/lib/churn"
        for i in range(3):
            make_files(d / f"d{i}", 400, self.now - i * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual([x for x in self.read_census()["rows"] if x["kind"] == "rises"], [])

    # Case 8
    # spec: specs/ap/census.md#R5
    def test_case8_log_place_over_and_under_limit(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [],
             "intent": "host", "repositories": [], "data": "none", "copy": "open",
             "places": [
                 {"at": "/var/lib/biglog", "ends": "log", "reason": "self rotated", "limit_mb": 1},
                 {"at": "/var/lib/smalllog", "ends": "log", "reason": "self rotated", "limit_mb": 1},
             ]},
        ])
        make_files(self.root / "var/lib/biglog", 1, self.now - 5 * DAY, size=2 * 1024 * 1024)
        make_files(self.root / "var/lib/smalllog", 400, self.now - 5 * DAY, size=100)
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        rows = self.read_census()["rows"]
        over = [x for x in rows if x["kind"] == "over_limit"]
        rises = [x for x in rows if x["kind"] == "rises"]
        self.assertEqual([x["path"] for x in over], ["/var/lib/biglog"])
        self.assertEqual(rises, [])

    # Case 9
    # spec: specs/ap/census.md#R5
    def test_case9_expiring_place_that_rises_says_end_removed_too_little(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [],
             "intent": "host", "repositories": [], "data": "none", "copy": "open",
             "places": [{"at": "/var/lib/agent-platform/reviews", "ends": "ap-shelf, 7 days"}]},
        ])
        make_files(self.root / "var/lib/agent-platform/reviews", 350, self.now - 5 * DAY)
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        rises = [x for x in self.read_census()["rows"] if x["kind"] == "rises"]
        self.assertEqual([x["path"] for x in rises], ["/var/lib/agent-platform/reviews"])
        self.assertEqual(rises[0]["ends"], "ap-shelf, 7 days")
        self.assertIn("removed too little", rises[0]["why"])

    # spec: specs/ap/census.md#R2
    def test_the_checkout_of_a_programs_repository_is_owned_and_no_other(self):
        self.write_programs([{"name": "host", "directory": "/root/workspace/work/host", "also": [], "intent": "host",
                              "repositories": ["lifecycle-platform", "lp-new"], "data": "none", "copy": "open", "places": []}])
        self.assertEqual(self.run_it("pass").returncode, 0)
        for name in ("lp-new", "lp-stray"): (self.root / "root/workspace/platforms" / name).mkdir()
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual([x["path"] for x in self.read_census()["rows"] if x["kind"] == "new"], ["/root/workspace/platforms/lp-stray"])

    def write_private(self, trees):
        (self.root / PROGRAMS_REL).with_name("private-copy.json").write_text(json.dumps(
            {"copy": {"a": {"trees": trees, "databases": ["postgres:box/usr/base"]}}, "left_out": {}}), encoding="utf-8")

    # spec: specs/ap/census.md#R7
    def test_nothing_private_is_named_deeper_wherever_it_lies(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [], "intent": "host", "repositories": [], "data": "none", "copy": "open", "places": []},
            {"name": "academy", "directory": "/root/workspace/work/academy", "also": [], "intent": "academy", "repositories": ["academy-platform"], "data": "pupils", "copy": "private"}])
        self.write_private(["/root/workspace/archive/edu-old", "/var/lib/read-only/rows/cards"])
        places = {"root/workspace/archive/academy-kim/kim": "/root/workspace/archive/academy", "root/workspace/archive/edu-old/kim": "/root/workspace/archive/edu-old",
                  "var/lib/read-only/kim": "/var/lib/read-only", "root/workspace/platforms/academy-platform/kim": "/root/workspace/platforms/academy-platform",
                  "root/.claude/projects/-root-workspace-work-academy-kim": "/root/.claude/projects"}
        for at in places: make_files(self.root / at, 350, self.now - 5 * DAY)
        r = self.run_it("pass")
        self.assertEqual({x["path"] for x in self.read_census()["rows"] if x["kind"] == "rises"}, set(places.values()), r.stderr)
        self.assertNotIn("kim", r.stdout + r.stderr + (self.state / "census.json").read_text(encoding="utf-8"))
        (self.root / PROGRAMS_REL).with_name("private-copy.json").unlink()  # without the list of what is private nothing is written
        before = (self.state / "census.json").read_bytes()
        self.assertNotEqual(self.run_it("pass").returncode, 0)
        self.assertEqual((self.state / "census.json").read_bytes(), before)

    # spec: specs/ap/census.md#R7
    def test_private_copy_below_agent_platform_stays_whole(self):
        self.write_private(["/var/lib/agent-platform/private/pupil-terms"])
        make_files(self.root / "var/lib/agent-platform/private/pupil-terms/pupil_sub", 350, self.now - 5 * DAY)
        make_files(self.root / "var/lib/agent-platform/other", 350, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual({x["path"] for x in self.read_census()["rows"] if x["kind"] == "rises"},
                         {"/var/lib/agent-platform/private/pupil-terms", "/var/lib/agent-platform/other"})
        self.assertNotIn("pupil_sub", (self.state / "census.json").read_text(encoding="utf-8"))
        (self.root / "var/lib/agent-platform/newthing").mkdir()
        self.assertEqual(self.run_it("pass", now=self.now + DAY).returncode, 0)
        self.assertEqual([x["path"] for x in self.read_census()["rows"] if x["kind"] == "new"],
                         ["/var/lib/agent-platform/newthing"])

    # spec: specs/ap/census.md#R6
    # spec: specs/ap/census.md#R7
    def test_what_is_written_as_one_path_is_counted_together_and_stays_until_it_shrinks(self):
        self.write_private(["/root/workspace/work/academy/deep/er"])  # inside a home: written as the home
        for at in ("root/workspace/archive/academy-a/x", "root/workspace/archive/academy-b", "root/.claude/projects/-root-a", "root/.claude/projects/-root-b/s",
                   "root/workspace/work/academy/deep/er", "root/workspace/work/academy/other"):
            make_files(self.root / at, 350, self.now - 5 * DAY)
        make_files(self.root / "root/.claude/projects/plain", 10, self.now - 30 * DAY)
        rises = lambda: {x["path"]: (x["files"], x["rise"], x["since"]) for x in self.read_census()["rows"] if x["kind"] == "rises"}
        self.assertEqual(self.run_it("pass").returncode, 0)
        first = rises()
        self.assertEqual({k: v[:2] for k, v in first.items()}, {"/root/workspace/archive/academy": (700, 700), "/root/.claude/projects": (710, 700), "/root/workspace/work/academy": (700, 700)})
        self.assertEqual(self.run_it("pass", now=self.now + 8 * DAY).returncode, 0)  # nothing rises any more, and nothing went
        self.assertEqual({k: (v[0], v[2]) for k, v in rises().items()}, {k: (v[0], v[2]) for k, v in first.items()})
        for at in ("root/workspace/archive/academy-b", "root/.claude/projects/-root-a", "root/workspace/work/academy/other"): shutil.rmtree(self.root / at)
        self.assertEqual(self.run_it("pass", now=self.now + 9 * DAY).returncode, 0)
        self.assertEqual(rises(), {})

    # spec: specs/ap/census.md#R3
    def test_without_dpkg_nothing_becomes_new_and_no_first_day_is_made(self):
        (self.root / "opt/known").mkdir()
        dpkg, ok = self.bin / "dpkg", None
        ok = dpkg.read_text(encoding="utf-8")
        dpkg.write_text("#!/bin/sh\nexit 2\n", encoding="utf-8")
        self.assertNotEqual(self.run_it("pass").returncode, 0)
        self.assertFalse((self.state / "census.json").exists())
        dpkg.write_text(ok, encoding="utf-8")
        self.run_it("pass"); first = self.read_census()["first_day"]
        dpkg.write_text("#!/bin/sh\nexit 2\n", encoding="utf-8")
        (self.root / "opt/other").mkdir()
        self.assertEqual(self.run_it("pass").returncode, 1)
        now = self.read_census()
        self.assertEqual((now["first_day"], [x for x in now["rows"] if x["kind"] == "new"], now["unread"]), (first, [], ["dpkg"]))

    # Case 10
    # spec: specs/ap/census.md#R7
    def test_case10_pupils_program_cuts_deeper_path_and_sanitizes_non_ascii(self):
        secret = self.root / "root/workspace/work/academy/alpha/beta/secret_pupil_dir"
        make_files(secret, 350, self.now - 5 * DAY)
        # Also create a non-ASCII directory directly in /opt.
        (self.root / "opt/한글dir").mkdir()
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        raw_out = r.stdout + r.stderr + (self.state / "census.json").read_text(encoding="utf-8")
        for forbidden in ("alpha", "beta", "secret_pupil_dir", "한글"):
            self.assertNotIn(forbidden, raw_out)
        d = self.read_census()
        rises = [x for x in d["rows"] if x["kind"] == "rises"]
        self.assertEqual([x["path"] for x in rises], ["/root/workspace/work/academy"])
        self.assertEqual(rises[0]["program"], "academy")
        self.assertIn("/opt/\\ud55c\\uae00dir", d["first_day"])

    # Case 11
    # spec: specs/ap/census.md#R7
    def test_case11_unreadable_directory_goes_to_unread_and_exits_1(self):
        mod = load_census()
        bad = self.root / "opt/unreadable"
        bad.mkdir()
        (self.root / "opt/ok").mkdir()
        real_scandir = os.scandir

        def fake_scandir(path):
            if os.path.normpath(str(path)) == os.path.normpath(str(bad)):
                raise PermissionError(13, "Permission denied", str(path))
            return real_scandir(path)

        with mock.patch.dict(os.environ, self.env, clear=False), mock.patch("os.scandir", side_effect=fake_scandir):
            rc = mod.main(["pass"])
        self.assertEqual(rc, 1)
        d = self.read_census()
        self.assertIn("/opt/unreadable", d["unread"])
        self.assertIn("/opt/ok", d["first_day"])

    # spec: specs/ap/census.md#R6
    # spec: specs/ap/census.md#R7
    def test_a_day_with_something_unread_takes_nothing_off(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [], "intent": "host", "repositories": [], "data": "none", "copy": "open",
             "places": [{"at": "/var/lib/logs", "ends": "log", "reason": "kept", "limit_mb": 1}]}])
        make_files(self.root / "var/lib/x/a", 400, self.now - 5 * DAY); make_files(self.root / "var/lib/x/b", 100, self.now - 5 * DAY)
        make_files(self.root / "var/lib/logs/deep", 2, self.now, size=1024 * 1024)
        (self.root / "opt/old").mkdir()
        mod, real = load_census(), os.scandir

        def a_pass(day, *shut):
            shut = {str(self.root / s) for s in shut}
            def scandir(path):
                if os.path.normpath(str(path)) in shut: raise PermissionError(13, "Permission denied", str(path))
                return real(path)
            with mock.patch.dict(os.environ, {**self.env, "AP_CENSUS_NOW": str(self.now + day * DAY)}), mock.patch("os.scandir", side_effect=scandir):
                rc = mod.main(["pass"])
            d = self.read_census()
            return rc, {(r["kind"], r["path"]): (r["files"], r["since"]) for r in d["rows"] if r["kind"] != "first_day"}, d["first_day"], d["peaks"]
        a_pass(0)
        (self.root / "opt/later").mkdir()
        rc, rows, first, peaks = a_pass(8)
        self.assertEqual((rc, sorted(rows)), (0, [("new", "/opt/later"), ("over_limit", "/var/lib/logs"), ("rises", "/var/lib/x/a")]))
        self.assertIn("/opt/old", first)
        self.assertEqual(a_pass(9, "var/lib/x/a", "var/lib/logs/deep", "opt"), (1, rows, first, peaks))
        self.assertEqual(a_pass(10), (0, rows, first, peaks))
        shutil.rmtree(self.root / "var/lib/x/a")
        self.assertNotIn(("rises", "/var/lib/x/a"), a_pass(11)[1])

    # spec: specs/ap/census.md#R6
    # spec: specs/ap/census.md#R7
    def test_a_shared_path_that_also_rises_itself_is_counted_once(self):
        for at, n in (("root/.claude/projects/-root-a", 350), ("root/.claude/projects/-root-b", 200), ("root/.claude/projects/-root-c", 200),
                      ("root/workspace/archive/academy", 350), ("root/workspace/archive/academy-x", 100)): make_files(self.root / at, n, self.now - 5 * DAY)
        want = {"/root/.claude/projects": (750, 750), "/root/workspace/archive/academy": (450, 450)}
        rises = lambda: {x["path"]: (x["files"], x["rise"]) for x in self.read_census()["rows"] if x["kind"] == "rises"}
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual((rises(), self.read_census()["peaks"]), (want, {k: v[0] for k, v in want.items()}))
        self.assertEqual(self.run_it("pass", now=self.now + 8 * DAY).returncode, 0)
        self.assertEqual(rises(), {k: (v[0], 0) for k, v in want.items()})

    # spec: specs/ap/census.md#R7
    def test_a_corrupt_file_stays_until_a_pass_ends(self):
        self.state.mkdir(parents=True, exist_ok=True)
        (self.state / "census.json").write_text("{not valid json", encoding="utf-8")
        table = self.root / PROGRAMS_REL
        good = table.read_text(encoding="utf-8"); table.write_text("{", encoding="utf-8")
        self.assertNotEqual(self.run_it("pass").returncode, 0)
        self.assertEqual((self.state / "census.json").read_text(encoding="utf-8"), "{not valid json")
        table.write_text(good, encoding="utf-8"); (self.root / "opt/later").mkdir()
        self.assertEqual(self.run_it("pass").returncode, 1)
        d = self.read_census()
        self.assertEqual((d["first_day"], (self.state / "census.json.unread").read_text(encoding="utf-8")), ([], "{not valid json"))
        self.assertIn("/opt/later", {x["path"] for x in d["rows"] if x["kind"] == "new"})

    # Found by comparing the program with a small model over random trees; one test for each fault.
    # spec: specs/ap/census.md#R4
    # spec: specs/ap/census.md#R7
    def test_a_directory_above_a_shared_path_counts_only_what_lies_beside_it(self):
        rises = lambda: {x["path"]: (x["files"], x["rise"]) for x in self.read_census()["rows"] if x["kind"] == "rises"}
        for case, made, want in (
                ("one file beside", {"academy-a": 300, "academy-b": 299, "other": 1}, {"/root/workspace/archive/academy": (599, 599)}),
                ("rises only together", {"academy-a": 200, "academy-b": 200}, {"/root/workspace/archive/academy": (400, 400)}),
                ("enough beside", {"academy-a": 300, "other": 300}, {"/root/workspace/archive/academy": (300, 300), "/root/workspace/archive/other": (300, 300)})):
            with self.subTest(case):
                shutil.rmtree(self.root / "root/workspace/archive", ignore_errors=True); shutil.rmtree(self.state, ignore_errors=True)
                for name, n in made.items(): make_files(self.root / "root/workspace/archive" / name, n, self.now - 5 * DAY)
                self.assertEqual(self.run_it("pass").returncode, 0)
                self.assertEqual(rises(), want)
        shutil.rmtree(self.root / "root/workspace/archive"); shutil.rmtree(self.state)
        make_files(self.root / "root/s/x/-a", 300, self.now - 5 * DAY); make_files(self.root / "root/s/x", 200, self.now - 5 * DAY); make_files(self.root / "root/s/y", 100, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual(rises(), {"/root/s/x": (500, 500)})

    # spec: specs/ap/census.md#R6
    # spec: specs/ap/census.md#R7
    def test_what_becomes_private_is_cut_in_the_earlier_file_too(self):
        make_files(self.root / "root/workspace/archive/kim-letters", 300, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        since = next(x["since"] for x in self.read_census()["rows"] if x["kind"] == "rises")
        rows = json.loads((self.root / PROGRAMS_REL).read_text(encoding="utf-8"))
        rows.append({"name": "kim", "directory": "/root/workspace/work/kim", "also": [], "intent": "kim", "repositories": [], "data": "pupils", "copy": "private"})
        self.write_programs(rows)
        for day in (1, 20):
            self.assertEqual(self.run_it("pass", now=self.now + day * DAY).returncode, 0)
            d = self.read_census()
            self.assertNotIn("kim-letters", json.dumps(d))
            self.assertEqual({(x["path"], x["files"], x["since"]) for x in d["rows"] if x["kind"] == "rises"}, {("/root/workspace/archive/kim", 300, since)})
            self.assertEqual([x for x in d["rows"] if x["kind"] == "new"], [])
            # kim is now a program row, so archive/kim-letters is owned (R2(d)) and leaves first_day (R3).
            self.assertNotIn("/root/workspace/archive/kim", d["first_day"])

    # spec: specs/ap/census.md#R7
    def test_an_earlier_file_with_one_wrong_value_is_kept_and_replaced(self):
        make_files(self.root / "opt/pile", 300, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        good = self.read_census()
        for case, spoil in (("path is a list", lambda d: d["rows"].append({**d["rows"][-1], "path": []})), ("path is null", lambda d: d["rows"][-1].update(path=None)),
                            ("path is no escape", lambda d: d["rows"][-1].update(path="/opt/\\x1")), ("path is not ASCII", lambda d: d["first_day"].append("/opt/책")),
                            ("since is a number", lambda d: d["rows"][-1].update(since=5)), ("a member is missing", lambda d: d["rows"][-1].pop("why")), ("a peak is text", lambda d: d["peaks"].update(x="9"))):
            with self.subTest(case):
                bad = json.loads(json.dumps(good)); spoil(bad); text = json.dumps(bad)
                (self.state / "census.json").write_text(text, encoding="utf-8")
                self.assertEqual(self.run_it("pass").returncode, 1)
                self.assertEqual((self.state / "census.json.unread").read_text(encoding="utf-8"), text)
                self.assertEqual(self.run_it("pass").returncode, 0)

    # spec: specs/ap/census.md#R7
    def test_a_listing_that_breaks_off_is_unread_and_the_walk_goes_on(self):
        make_files(self.root / "root/s", 3, self.now - 5 * DAY); make_files(self.root / "var/lib/pile", 300, self.now - 5 * DAY)
        mod, real, shut = load_census(), os.scandir, str(self.root / "root/s")

        class Broken:
            def __init__(self, it): self.it = it
            def __enter__(self): return self
            def __exit__(self, *a): self.it.close()
            def __iter__(self): return self
            def __next__(self): raise OSError(5, "Input/output error")
            def close(self): self.it.close()
        with mock.patch.dict(os.environ, self.env), mock.patch("os.scandir", side_effect=lambda p: Broken(real(p)) if os.path.normpath(str(p)) == shut else real(p)):
            self.assertEqual(mod.main(["pass"]), 1)
        d = self.read_census()
        self.assertEqual((d["unread"], [x["path"] for x in d["rows"] if x["kind"] == "rises"]), (["/root/s"], ["/var/lib/pile"]))

    # spec: specs/ap/census.md#R5
    # spec: specs/ap/census.md#R7
    def test_places_are_matched_by_the_true_path_and_shown_by_the_written_one(self):
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [], "intent": "host", "repositories": [], "data": "none", "copy": "open",
             "places": [{"at": "/root/kept/책", "ends": "ap-shelf, 3 days"}, *({"at": f"/root/logs/-{x}", "ends": "log", "reason": "kept", "limit_mb": 0} for x in "xy"),
                        {"at": "/root/workspace/archive/academy", "ends": "log", "reason": "kept", "limit_mb": 9}]},
            {"name": "academy", "directory": "/root/workspace/work/academy", "also": [], "intent": "academy", "repositories": [], "data": "pupils", "copy": "private"}])
        make_files(self.root / "root/kept/책", 300, self.now - 5 * DAY); make_files(self.root / "root/workspace/archive/academy-a", 300, self.now - 5 * DAY)
        for x in "xy": make_files(self.root / f"root/logs/-{x}", 1, self.now)
        for day in (0, 2):
            self.assertEqual(self.run_it("pass", now=self.now + day * DAY).returncode, 0)
            rows = [x for x in self.read_census()["rows"] if x["kind"] in ("rises", "over_limit")]
            if not day: since = rows[0]["since"]
            self.assertEqual(sorted((x["kind"], x["path"], x["ends"], x["since"]) for x in rows), sorted([("over_limit", "/root/logs", "log", since),
                             ("rises", "/root/kept/\\ucc45", "ap-shelf, 3 days", since), ("rises", "/root/workspace/archive/academy", "log", since)]))

    # spec: specs/ap/census.md#R7
    def test_a_name_that_is_not_ascii_rises_like_any_other(self):
        for n in ("한글", "영어"): make_files(self.root / "opt" / n, 350, self.now - 5 * DAY)
        make_files(self.root / "opt/책장/plain", 350, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        self.assertEqual({x["path"]: x["files"] for x in self.read_census()["rows"] if x["kind"] == "rises"}, {"/opt/\\ud55c\\uae00": 350, "/opt/\\uc601\\uc5b4": 350, "/opt/\\ucc45\\uc7a5/plain": 350})

    # Case 12
    # spec: specs/ap/census.md#R7
    def test_case12_corrupt_census_json_is_preserved_and_reported(self):
        self.state.mkdir(parents=True, exist_ok=True)
        (self.state / "census.json").write_text("{not valid json", encoding="utf-8")
        (self.root / "opt/x").mkdir()
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 1)
        self.assertEqual((self.state / "census.json.unread").read_text(encoding="utf-8"), "{not valid json")
        d = self.read_census()
        self.assertTrue(any("census.json.unread" in u for u in d["unread"]), d["unread"])
        self.assertEqual(d["first_day"], [])

    # Case 13
    # spec: specs/ap/census.md#R1
    def test_case13_without_pass_writes_nothing(self):
        (self.root / "opt/a").mkdir()
        before = self.snapshot_tree()
        r = self.run_it("--json")
        self.assertEqual(r.returncode, 0, r.stderr)
        after = self.snapshot_tree()
        self.assertEqual(before, after)
        self.assertFalse(self.state.exists())
        parsed = json.loads(r.stdout)
        self.assertIn("rows", parsed)

    # Case 14
    # spec: specs/ap/census.md#R4
    def test_case14_symlink_to_big_directory_not_followed(self):
        big = self.tmp / "outside_big"
        make_files(big, 500, self.now - 5 * DAY)
        (self.root / "opt/link_to_big").symlink_to(big)
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual([x for x in self.read_census()["rows"] if x["kind"] == "rises"], [])

    # Case 15 + two separate risers + places validation + real host/programs.json + service unit
    # spec: specs/ap/census.md#R4
    # spec: specs/ap/census.md#R5
    def test_two_separate_risers_and_live_and_git_excluded(self):
        make_files(self.root / "var/lib/parent/a", 350, self.now - 5 * DAY)
        make_files(self.root / "var/lib/parent/b", 350, self.now - 5 * DAY)
        make_files(self.root / "var/lib/parent/.git/objects", 400, self.now - 5 * DAY)
        make_files(self.root / "var/lib/parent/node_modules/pkg", 400, self.now - 5 * DAY)
        self.write_programs([
            {"name": "host", "directory": "/root/workspace/work/host", "also": [],
             "intent": "host", "repositories": [], "data": "none", "copy": "open",
             "places": [{"at": "/var/lib/live_db", "ends": "live"}]},
        ])
        make_files(self.root / "var/lib/live_db", 400, self.now - 5 * DAY)
        r = self.run_it("pass")
        self.assertEqual(r.returncode, 0, r.stderr)
        rises = sorted(x["path"] for x in self.read_census()["rows"] if x["kind"] == "rises")
        self.assertEqual(rises, ["/var/lib/parent/a", "/var/lib/parent/b"])

    # spec: specs/ap/census.md#R5
    def test_places_validation_and_real_table(self):
        mod = load_census()
        bad_lists = [
            [{"ends": "live"}],
            [{"at": "/var/lib/a"}],
            [{"at": "/var/lib/a", "ends": "log"}],
            [{"at": "/var/lib/a", "ends": "log", "reason": "ok"}],
            [{"at": "/var/lib/a", "ends": "log", "limit_mb": 10}],
            [{"at": "/var/lib/a", "ends": "live"}, {"at": "/var/lib/a", "ends": "owner"}],
            [{"at": "var/lib/a", "ends": "live"}],
        ]
        for bad in bad_lists:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                mod.validate_places(bad)
        real_table = json.loads((REPO / "host/programs.json").read_text(encoding="utf-8"))
        host_rows = [r for r in real_table if r["name"] == "host"]
        self.assertEqual(len(host_rows), 1)
        self.assertIn("places", host_rows[0])
        places = mod.validate_places(host_rows[0]["places"])
        self.assertEqual(len(places), 10)
        expected = {
            "/var/lib/postgresql": "live",
            "/var/lib/docker": "live",
            "/var/lib/containerd": "live",
            "/var/lib/agent-platform/pg": "live",
            "/var/lib/agent-platform/reviews": "ap-shelf, 7 days",
            "/root/.config/gcloud/logs": "log",
            "/root/.claude/projects": "ap-shelf, 3 days",
            "/root/.gemini/antigravity-cli": "ap-shelf, 1 days",
            "/root/.agy-accounts/a/.gemini/antigravity-cli": "ap-shelf, 1 days",
            "/root/.agy-accounts/b/.gemini/antigravity-cli": "ap-shelf, 1 days",
        }
        self.assertEqual({p["at"]: p["ends"] for p in places}, expected)
        gcloud = next(p for p in places if p["at"] == "/root/.config/gcloud/logs")
        self.assertEqual((gcloud["reason"], gcloud["limit_mb"]), ("gcloud keeps its own, 30 days", 200))
        others = {r["name"]: {p["at"]: p["ends"] for p in mod.validate_places(r["places"])} for r in real_table if r["name"] != "host"}
        self.assertEqual(others, {
            "studio": {"/var/lib/studio": "live"},
            "academy": {"/var/lib/ontology-platform/academy": "owner", "/var/lib/gang-a": "owner", "/var/lib/academy-read": "owner",
                        "/var/lib/academy-gated-writes": "owner", "/root/workspace/private/academy-records": "owner",
                        "/root/workspace/private/lms-page-source": "owner", "/root/workspace/private/textbook-structure": "owner"},
            "phone": {"/var/lib/phoneagent": "owner", "/var/lib/phoneworker": "owner", "/var/lib/line-gateway": "owner"},
            "learning": {"/var/lib/learn-backend-arch": "owner", "/var/lib/learn-tutor": "owner"}})

    # spec: specs/ap/census.md#R5
    def test_the_real_table_names_nothing_below_a_place_of_pupils(self):
        self.write_programs(json.loads((REPO / "host/programs.json").read_text(encoding="utf-8")))
        make_files(self.root / "var/lib/studio/files/new", 400, self.now - 5 * DAY)
        make_files(self.root / "var/lib/academy-read/prints/new", 400, self.now - 5 * DAY)
        self.assertEqual(self.run_it("pass").returncode, 0)
        (self.root / "var/lib/studio/other").mkdir()
        r = self.run_it("pass", now=self.now + DAY)
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn("/var/lib/studio", r.stdout + (self.state / "census.json").read_text(encoding="utf-8"))
        self.assertEqual([(x["path"], x["program"], x["ends"]) for x in self.read_census()["rows"] if x["kind"] == "rises"], [("/var/lib/academy-read", "academy", "owner")])

    # spec: specs/ap/census.md#R5
    def test_a_place_in_two_rows_is_refused(self):
        place = {"places": [{"at": "/var/lib/a", "ends": "live"}]}
        row = {"directory": "/root/workspace/work/x", "also": [], "repositories": [], "data": "none", "copy": "open"}
        self.write_programs([{**row, **place, "name": "x", "intent": "x"}, {**row, **place, "name": "y", "intent": "y"}])
        r = self.run_it("pass")
        self.assertNotEqual(r.returncode, 0)
        self.assertIn("a place stands in two rows", r.stderr)
        self.assertFalse((self.state / "census.json").exists())

    # spec: specs/ap/census.md#R8
    def test_service_runs_the_census_before_the_pass_and_apart_from_it(self):
        svc = (REPO / "deploy/ap-place.service").read_text(encoding="utf-8").splitlines()
        self.assertIn("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-place pass --from 2027-01-10", svc)
        self.assertIn("ExecStartPre=-/usr/bin/timeout 900 /usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-census pass", svc)
        self.assertFalse([line for line in svc if line.startswith("TimeoutStop")])
        limit = {k: int(v[:-1]) for k, _, v in (line.partition("=") for line in svc) if k in ("MemoryHigh", "MemoryMax") and v.endswith("M")}
        self.assertLess(limit["MemoryHigh"], limit["MemoryMax"])


if __name__ == "__main__":
    unittest.main()
