"""Tests of scripts/ap-place and deploy/ap-place.{service,timer} (specs/ap/place.md): synthetic repositories and a synthetic /proc only."""
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path
from unittest import mock

sys.path.insert(0, str(Path(__file__).resolve().parent))
from test_ap_shelf import _make_fake_ont, _obj  # noqa: E402

REPO = Path(__file__).resolve().parents[1]
SCRIPT = REPO / "scripts" / "ap-place"
HOST = {"object_type": "host", "native_key": "local"}
PROGRAMS = f"{REPO}/host/programs.json".lstrip("/")
PAST, NEVER = "2026-01-01", "2999-01-01"
START, FINISHED = "Starting ap-private-copy.service - Nightly copy...", "Finished ap-private-copy.service - Nightly copy."
EQUAL = "small: sent x, 9 bytes; fetched, decrypted, 1 of 1 files equal"


class Place(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-place-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.root, self.bin = self.tmp / "root", self.tmp / "bin"
        self.space = self.root / "root/workspace"
        self.work, self.state = self.space / "work", self.root / "var/lib/agent-platform/place"
        for d in ("proc/self", "etc/systemd/system", "etc/agent-platform", "var/lib/agent-platform/archive", "root/.claude", "root/workspace/tools",
                  "root/workspace/platforms", "root/workspace/work/lead", "root/workspace/work/host/wt"):
            (self.root / d).mkdir(parents=True)
        self.bin.mkdir()
        (self.root / "proc/self/mountinfo").write_text("1 0 8:1 / / rw - ext4 /dev/sda1 rw\n")
        (self.root / PROGRAMS).parent.mkdir(parents=True)
        self.json(PROGRAMS, [{"name": "host", "directory": "/root/workspace/work/host", "also": []}])
        self.held()
        self.json("etc/agent-platform/protected-worktrees.json", {"paths": []})
        _make_fake_ont(self.bin)
        self.nightly(START, EQUAL, FINISHED)
        self.env = {"PATH": f"{self.bin}:{os.environ['PATH']}", "HOME": str(self.tmp), "AP_SHELF_ROOT": str(self.root), "GIT_CONFIG_NOSYSTEM": "1",
                    **{f"GIT_{w}_{k}": v for w in ("AUTHOR", "COMMITTER") for k, v in (("NAME", "T"), ("EMAIL", "t@example.invalid"))}}
        self.main = self.space / "platforms/lp"
        self.git(self.tmp, "init", "-q", "--bare", "-b", "main", "origin.git")
        self.git(self.tmp, "clone", "-q", str(self.tmp / "origin.git"), str(self.main))
        (self.main / ".gitignore").write_text("node_modules\n__pycache__/\nout/\n*.local\n")
        (self.main / "a.txt").write_text("a\n")
        self.commit(self.main, "first")
        self.git(self.main, "push", "-q", "origin", "main")

    def json(self, rel, value):
        p = self.root / rel
        p.write_text(json.dumps(value))
        p.chmod(0o644)

    def nightly(self, *lines):
        """What journalctl says; a run that ended 0 has a line "Finished" of systemd's."""
        (self.bin / "journalctl").write_text("#!/bin/sh\ncat <<'E'\n" + "\n".join(lines) + "\nE\n")
        (self.bin / "journalctl").chmod(0o755)

    def held(self, *paths):
        self.json("var/lib/agent-platform/archive/held-paths.json", {"schema_version": 1, "held": list(paths)})

    def git(self, at, *args):
        return subprocess.run(["git", "-C", str(at), *args], check=True, capture_output=True, text=True, env=self.env).stdout.strip()

    def commit(self, at, name):
        self.git(at, "add", "-A")
        self.git(at, "commit", "-qm", name)
        return self.git(at, "rev-parse", "HEAD")

    def tree(self, name, land="merge", push=True):
        """A worktree with one commit of its own, landed in the named way."""
        at = self.work / "host/wt" / name
        self.git(self.main, "worktree", "add", "-q", "-b", name, str(at), "origin/main")
        (at / f"{name}.txt").write_text(name + "\n")
        self.commit(at, name)
        if push:
            self.git(at, "push", "-q", "origin", name)
        if land:
            self.git(self.main, "merge", "-q", *(["--no-ff", "-m", "land"] if land == "merge" else ["--squash"]), name)
            if land == "squash":
                self.commit(self.main, "land")
            self.git(self.main, "push", "-q", "origin", "main")
        return at

    def own(self, at):
        return Path(self.git(at, "rev-parse", "--absolute-git-dir"))

    def age(self, days=3):
        """Everything was last used some days ago."""
        t = time.time() - days * 86400
        for top in (self.work, self.main / ".git/worktrees"):
            for d, ds, fs in os.walk(top):
                for n in [".", *ds, *fs]:
                    os.utime(os.path.join(d, n), (t, t), follow_symlinks=False)

    def run_it(self, *args):
        return subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True, env=self.env, cwd=self.tmp)

    def rows(self):
        return {r["path"].removeprefix(str(self.work) + "/").removeprefix("host/wt/"): r for r in json.loads((self.state / "list.json").read_text())["rows"]}

    def day_before(self):
        """The pass of the day before, which removes nothing and has seen what is landed."""
        r = self.run_it("pass", "--from", NEVER)
        found = json.loads((self.state / "list.json").read_text())
        for row in found["rows"]:
            if "since" in row:
                row["since"] -= 86400
        (self.state / "list.json").write_text(json.dumps(found))
        return r

    def two_days(self):
        self.age()
        self.day_before()
        return self.run_it("pass", "--from", PAST)

    # spec: specs/ap/place.md#R1
    # spec: specs/ap/place.md#R5
    def test_what_has_landed_goes_and_comes_back_by_the_line_of_the_log(self):
        merged, squashed, loose = self.tree("merged"), self.tree("squashed", "squash"), self.tree("loose")
        self.git(loose, "checkout", "-q", "--detach")
        self.git(self.main, "branch", "-qD", "loose")  # its commit stands on main
        for d in ("node_modules/x", "__pycache__"):
            (merged / d).mkdir(parents=True)
        (merged / "node_modules/x/i.js").write_text("x")
        (merged / "__pycache__/a.cpython-312.pyc").write_text("x")
        heads = {at: self.git(at, "rev-parse", "HEAD") for at in (merged, squashed, loose)}
        r = self.two_days()
        self.assertEqual((r.returncode, [at.exists() for at in heads]), (0, [False] * 3), r.stdout + r.stderr + str(self.rows()))
        log = [json.loads(x) for x in (self.state / "gone.jsonl").read_text().splitlines()]
        self.assertEqual([x["act"] for x in log], ["going", "gone"] * 3)
        for x in log[1::2]:
            subprocess.run(x["undo"].split(), check=True, capture_output=True, env=self.env)
            self.assertEqual(self.git(x["path"], "rev-parse", "HEAD"), heads[Path(x["path"])])
        self.assertEqual(self.git(merged, "branch", "--show-current"), "merged")

    # spec: specs/ap/place.md#R1
    # spec: specs/ap/place.md#R2
    # spec: specs/ap/place.md#R3
    def test_everything_else_stays_and_says_why(self):
        names = ("control dirty untracked ignored ignored_dir assumed skipped rebasing reflog bisect nested cache mounted locked named linked holder "
                 "held_one protected busy opened used").split()
        at = {n: self.tree(n) for n in names}
        at["unpushed"] = self.tree("unpushed", land=None, push=False)
        at["pushed"] = self.tree("pushed", land=None)
        at["nothing"] = self.tree("nothing", land=None, push=False)
        self.git(at["nothing"], "revert", "--no-edit", "HEAD")
        at["empty"] = self.work / "host/wt/empty"
        self.git(self.main, "worktree", "add", "-q", "-b", "empty", str(at["empty"]), "origin/main")
        (at["dirty"] / "a.txt").write_text("changed\n")
        (at["untracked"] / "note.md").write_text("n")
        (at["ignored"] / "keys.local").write_text("n")
        (at["ignored_dir"] / "out/node_modules").mkdir(parents=True)
        (at["ignored_dir"] / "out/node_modules/result.json").write_text("n")
        for n, flag in (("assumed", "--assume-unchanged"), ("skipped", "--skip-worktree")):
            self.git(at[n], "update-index", flag, "a.txt")
            (at[n] / "a.txt").write_text("changed\n")
        (self.own(at["rebasing"]) / "rebase-merge").mkdir()
        self.git(at["reflog"], "checkout", "-q", "--detach")
        (at["reflog"] / "b.txt").write_text("b")
        self.commit(at["reflog"], "on no branch")
        self.git(at["reflog"], "checkout", "-q", "reflog")
        self.git(at["bisect"], "update-ref", "refs/bisect/bad", "HEAD")
        (at["nested"] / "node_modules/x/.git").mkdir(parents=True)
        (at["cache"] / "__pycache__").mkdir()
        (at["cache"] / "__pycache__/notes.txt").write_text("n")
        with open(self.root / "proc/self/mountinfo", "a") as f:
            f.write(f"2 1 8:1 / {at['mounted']}/data rw - ext4 /dev/sda1 rw\n")
        self.git(self.main, "worktree", "lock", str(at["locked"]))
        (self.root / "etc/systemd/system/x.service").write_text(f"[Service]\nExecStart=/root/workspace/work/host/wt/named/run\n")
        (at["linked"] / "node_modules").mkdir()
        (at["holder"] / "node_modules").symlink_to(at["linked"] / "node_modules")
        (at["holder"] / "later.md").write_text("n")  # so that it stays itself
        self.held("/root/workspace/work/host/wt/held_one")
        self.json("etc/agent-platform/protected-worktrees.json", {"paths": ["/root/workspace/work/host/wt/protected"]})
        for pid, n in ((41, "busy"), (42, "opened")):
            (self.root / f"proc/{pid}/fd").mkdir(parents=True)
            (self.root / f"proc/{pid}/cwd").symlink_to(at[n] if n == "busy" else "/")
        (self.root / "proc/42/fd/3").symlink_to(at["opened"] / "a.txt")
        self.age()
        os.utime(at["used"] / "a.txt")
        self.day_before()
        r = self.run_it("pass", "--from", PAST)
        rows = self.rows()
        self.assertEqual([n for n in at if not at[n].exists()], ["control"], r.stderr)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        for n, kind, why in (
            ("control", "landed", "gone"), ("dirty", "half", "1 files in no commit"), ("untracked", "half", "1 files in no commit"),
            ("ignored", "half", "1 files in no commit"), ("ignored_dir", "half", "1 files in no commit"),
            ("assumed", "half", "1 files in no commit"), ("skipped", "half", "1 files in no commit"),
            ("rebasing", "landed", "its Git directory holds rebase-merge"), ("reflog", "landed", "1 commits that no branch holds"),
            ("bisect", "landed", "its Git directory holds bad"), ("nested", "landed", "another repository stands in it"),
            ("cache", "landed", "its __pycache__ holds other files"), ("mounted", "landed", "something is mounted in it"), ("locked", "landed", "locked"),
            ("named", "landed", "a unit, a cron file or an installed link names it"), ("linked", "landed", "a link of another worktree points into it"),
            ("held_one", "landed", "a held path"), ("protected", "landed", "a held path"), ("busy", "landed", "a process is in it"),
            ("opened", "landed", "a process is in it"), ("used", "landed", "used in the last day"), ("unpushed", "half", "1 commits only here"),
            ("pushed", "half", "not landed"), ("nothing", "half", "2 commits only here"), ("empty", "empty", "nothing of its own"),
        ):
            with self.subTest(n):
                self.assertEqual((rows[n]["kind"], rows[n]["why"]), (kind, why))

    # spec: specs/ap/place.md#R3
    def test_a_hold_keeps_what_it_names_and_a_bare_one_keeps_all(self):
        at = self.tree("one")
        names = "a hold names it, its repository or a directory above one of them"
        for effect, subject, why in (("nothing moves in /root/workspace/work/host", HOST, names), ("Freeze: /root/workspace/work.", HOST, names),
                                     ("/root/workspace/work는 건드리지 않는다", HOST, names),  # "do not touch work": the particle stands at the path
                                     ("/root/workspace/work/host/wt에서 멈춘다", HOST, names), ("nothing is deleted below /root", HOST, names),
                                     ("keep ~/workspace/work/", HOST, names), ("see file:///root/workspace/work", HOST, names), ("no change of /root/workspace/work/host/wt/on*", HOST, names),
                                     ("freeze /root/workspace/platforms", HOST, names),  # its repository lies there
                                     ("the worktree one", HOST, names), ("lp AGENTS.md and README.md", None, names), ("", HOST, "a hold names no path"),
                                     ("stop", {"object_type": "finding", "native_key": "f"}, "a hold names no path")):
            with self.subTest(effect):
                _make_fake_ont(self.bin, holds=[_obj("hold", "h", {"status": "active", "effect": effect, "subject": subject})])
                self.two_days()
                self.assertEqual((at.exists(), self.rows()["one"]["why"]), (True, why))
        _make_fake_ont(self.bin, holds=[_obj("hold", "h", {"status": "released", "effect": "", "subject": HOST}),
                                        _obj("hold", "i", {"status": "active", "effect": "no change of /root/workspace/work/host/wt/other, /root/workspace/tools/* and specs/*; /root/workspace/work/host/wt/on은 둔다", "subject": HOST})])
        self.two_days()
        self.assertFalse(at.exists())

    # spec: specs/ap/place.md#R3
    def test_what_cannot_be_read_keeps_all_and_fails_the_pass(self):
        at = self.tree("one")
        _make_fake_ont(self.bin, fail=True)
        r = self.two_days()
        self.assertEqual((r.returncode, at.exists(), self.rows()["one"]["why"]), (1, True, "could not be read: store"))
        _make_fake_ont(self.bin)
        (self.root / "var/lib/agent-platform/archive/held-paths.json").unlink()
        r = self.two_days()
        self.assertEqual((r.returncode, at.exists(), self.rows()["one"]["why"]), (1, True, "could not be read: held-paths"))
        self.held()
        (self.root / "proc/43").mkdir()
        (self.root / "proc/43/fd").write_text("")
        r = self.two_days()
        self.assertEqual((r.returncode, at.exists(), self.rows()["one"]["why"]), (1, True, "could not be read: processes"))
        (self.root / "proc/43/fd").unlink()
        broken = self.space / "platforms/broken"
        (broken / ".git").mkdir(parents=True)
        r = self.two_days()
        self.assertEqual((r.returncode, at.exists(), self.rows()["one"]["why"]), (1, True, f"could not be read: {broken}"))

    # spec: specs/ap/place.md#R3
    def test_a_link_into_a_worktree_keeps_it_wherever_the_link_stands(self):
        at = {n: self.tree(n) for n in "control unread within committed chained trunk".split()}
        for n in at:
            (at[n] / "node_modules").mkdir()
        holder = {n: self.tree(f"h-{n}", land=None) for n in ("unread", "within", "committed", "chained")}
        (holder["unread"] / "node_modules").symlink_to(at["unread"] / "node_modules")
        (self.own(holder["unread"]) / "index").write_text("damaged")
        (holder["within"] / "out/deep").mkdir(parents=True)
        (holder["within"] / "out/deep/x").symlink_to(at["within"] / "node_modules")
        (holder["committed"] / "ln").symlink_to("../committed/node_modules")
        self.commit(holder["committed"], "a link")
        (at["chained"] / "node_modules/x").symlink_to(self.tmp)
        (holder["chained"] / "node_modules").symlink_to(at["chained"] / "node_modules/x")
        (self.main / "node_modules").symlink_to(at["trunk"] / "node_modules")
        r = self.two_days()
        self.assertEqual({n for n in at if not at[n].exists()}, {"control"}, r.stderr)
        for n in holder:
            self.assertEqual(self.rows()[n]["why"], "a link of another worktree points into it")
        self.assertTrue(self.rows()["h-unread"]["why"].startswith("could not be read"))

    # spec: specs/ap/place.md#R3
    def test_a_worktree_that_is_not_there_is_unread_unless_git_calls_it_prunable(self):
        at, away = self.tree("one"), self.tmp / "away"
        self.git(self.main, "worktree", "add", "-q", "--detach", str(away), "origin/main")
        self.git(self.main, "worktree", "lock", str(away))
        shutil.rmtree(away)
        r = self.two_days()
        self.assertEqual((r.returncode, at.exists(), self.rows()["one"]["why"]), (1, True, f"could not be read: {self.main}"))
        self.git(self.main, "worktree", "unlock", str(away))
        self.assertEqual((self.two_days().returncode, at.exists()), (0, False))

    # spec: specs/ap/place.md#R3
    def test_a_link_that_goes_during_the_look_hides_no_other(self):
        loader = importlib.machinery.SourceFileLoader("ap_place", str(SCRIPT))
        place = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
        loader.exec_module(place)
        for n in range(9):
            (self.bin / f"ln{n}").symlink_to(f"/nowhere/{n}")
        real, asked = os.readlink, []

        def readlink(path, **kw):
            asked.append(path)
            if len(asked) == 1:
                raise FileNotFoundError(path)
            return real(path, **kw)
        with mock.patch("os.readlink", readlink):
            self.assertEqual(len(set(place.links_in(str(self.bin)))), 8)

    # spec: specs/ap/place.md#R5
    def test_a_hold_set_while_a_pass_runs_stops_the_removals_that_are_left(self):
        trees = [self.tree(n) for n in ("one", "two")]
        real = shutil.which("git")
        _make_fake_ont(self.bin, holds=[_obj("hold", "h", {"status": "active", "effect": "freeze /root/workspace/work", "subject": HOST})])
        (self.bin / "ont-data.json").rename(self.bin / "frozen.json")
        _make_fake_ont(self.bin)
        (self.bin / "git").write_text(f'#!/bin/sh\ncase "$*" in *"worktree remove"*) cp {self.bin}/frozen.json {self.bin}/ont-data.json;; esac\nexec {real} "$@"\n')
        (self.bin / "git").chmod(0o755)
        r = self.two_days()
        self.assertEqual([t.exists() for t in trees], [False, True], r.stderr)
        self.assertEqual(self.rows()["two"]["why"], "a hold names it, its repository or a directory above one of them")

    # spec: specs/ap/place.md#R4
    def test_nothing_goes_before_the_day_nor_on_the_first_sight(self):
        at = self.tree("one")
        self.age()
        for first in (PAST, PAST, NEVER):
            self.assertEqual(self.run_it("pass", "--from", first).returncode, 0)
            self.assertEqual((at.exists(), self.rows()["one"]["why"]), (True, "seen landed for less than a day"))
        self.day_before()
        self.run_it("pass", "--from", NEVER)
        self.assertEqual((at.exists(), self.rows()["one"]["why"]), (True, ""))
        self.assertFalse((self.state / "gone.jsonl").exists())

    # spec: specs/ap/place.md#R4
    def test_a_broken_list_delays_a_removal_and_stops_no_pass(self):
        at = self.tree("one")
        self.age()
        self.day_before()
        (self.state / "list.json").write_text('{"rows": [')
        self.assertEqual(self.run_it("pass", "--from", PAST).returncode, 0)
        self.assertEqual((at.exists(), self.rows()["one"]["why"]), (True, "seen landed for less than a day"))

    # spec: specs/ap/place.md#R5
    def test_a_removal_that_git_refuses_ends_the_pass(self):
        trees = [self.tree(n) for n in ("one", "two")]
        real = shutil.which("git")
        (self.bin / "git").write_text(f'#!/bin/sh\ncase "$*" in *"worktree remove"*) echo refused >&2; exit 1;; esac\nexec {real} "$@"\n')
        (self.bin / "git").chmod(0o755)
        r = self.two_days()
        self.assertEqual((r.returncode, [t.exists() for t in trees]), (1, [True, True]))
        self.assertEqual([self.rows()[n]["why"] for n in ("one", "two")], ["git worktree remove failed", ""])
        self.assertEqual(json.loads((self.state / "gone.jsonl").read_text().splitlines()[-1])["said"], "refused")
        (self.bin / "git").unlink()  # the cause may have gone, but nobody has looked at it
        _make_fake_ont(self.bin, fail=True)  # a pass that keeps it for another reason does not forget it
        self.run_it("pass", "--from", PAST)
        self.assertEqual(self.rows()["one"]["why"], "could not be read: store")
        _make_fake_ont(self.bin)
        self.assertEqual((self.run_it("pass", "--from", PAST).returncode, [t.exists() for t in trees]), (0, [True, False]))
        self.assertEqual(self.rows()["one"]["why"], "git worktree remove failed")

    # spec: specs/ap/place.md#R6
    def test_the_list_names_the_foreign_and_what_has_no_copy_and_the_look_writes_nothing(self):
        self.tree("mine", land=None, push=False)
        self.git(self.main, "worktree", "add", "-q", "--detach", str(self.tmp / "away"), "origin/main")
        (self.work / "zz-odd").mkdir()
        odd = f"{self.work}/zz-odd"
        self.nightly(START, "private-copy: gap 1 uncovered: /of/the/run/before", START, f"private-copy: gap 2 uncovered: <academy directory>, {odd}", EQUAL)
        self.tree("apart", land=None)
        (self.main / "b.txt").write_text("b\n")
        self.commit(self.main, "main goes on")
        self.git(self.main, "push", "-q", "origin", "main")
        (self.main / "a.txt").write_text("changed\n")
        objects = self.git(self.main, "count-objects")
        r = self.run_it("--json")
        self.assertEqual(self.git(self.main, "count-objects"), objects)
        self.assertEqual((r.returncode, self.state.exists()), (0, False), r.stderr)
        found = json.loads(r.stdout)
        self.assertEqual(found["unread"], [])
        rows = {(x["kind"], x["path"].removeprefix(str(self.tmp) + "/")): x["why"] for x in found["rows"]}
        space = "root/root/workspace/"
        self.assertEqual(rows[("foreign", space + "work/zz-odd")], "no program owns it")
        self.assertEqual(rows[("no_copy", space + "work/zz-odd")], "in no nightly copy")
        self.assertEqual(rows[("no_copy", "<academy directory>")], "in no nightly copy")
        self.assertNotIn(("no_copy", "/of/the/run/before"), rows)
        self.assertEqual(rows[("foreign", "away")], "a worktree outside work/")
        self.assertEqual(rows[("half", space + "platforms/lp")], "1 files in no commit")
        self.assertEqual(rows[("no_copy", space + "platforms/lp")], "1 branches with commits only here")
        self.assertEqual([p for k, p in rows if k == "foreign"], ["away", space + "work/zz-odd"])
        self.assertIn("half done: 3\n", self.run_it().stdout)

    # spec: specs/ap/place.md#R6
    def test_the_list_says_what_it_could_not_read(self):
        (self.root / PROGRAMS).write_text("{")
        self.nightly()
        r = self.run_it("pass", "--from", NEVER)
        self.assertEqual((r.returncode, json.loads(r.stdout)["unread"]), (1, ["programs", "copies"]))

    # spec: specs/ap/place.md#R6
    def test_a_nightly_copy_that_failed_is_not_read_as_one_without_gaps(self):
        gap = "private-copy: gap 1 uncovered: /a/gap"
        for lines, gaps in ((("private-copy: gap_root_unreadable: /x", EQUAL), []), (("private-copy: busy",), []), ((EQUAL,), []), ((), []),
                            (("private-copy: small: send_failed", gap), ["/a/gap"])):
            with self.subTest(lines):
                self.nightly(START, EQUAL, FINISHED, START, *lines)
                found = json.loads(self.run_it("--json").stdout)
                self.assertEqual((found["unread"], [r["path"] for r in found["rows"] if r["why"] == "in no nightly copy"]), (["copies"], gaps))

    # spec: specs/ap/place.md#R6
    def test_what_the_nightly_copy_leaves_out_by_name_is_neither_a_gap_nor_a_failure(self):
        named = "private-copy: in no copy, 2 named: /by/name (below real/), 1 files directly in /work"
        gap = "private-copy: gap 1 uncovered: /a/gap"
        for lines, unread, gaps in (((EQUAL, named, FINISHED), [], []), ((gap, EQUAL, named), [], ["/a/gap"]), ((EQUAL, named), ["copies"], []),
                                    (("private-copy: small: send_failed", EQUAL, named), ["copies"], [])):
            with self.subTest(lines):
                self.nightly(START, *lines)
                found = json.loads(self.run_it("--json").stdout)
                self.assertEqual((found["unread"], [r["path"] for r in found["rows"] if r["why"] == "in no nightly copy"]), (unread, gaps))

    # spec: specs/ap/place.md#R7
    def test_the_units(self):
        svc, tmr = ((REPO / "deploy" / f"ap-place.{x}").read_text().splitlines() for x in ("service", "timer"))
        self.assertRegex("\n".join(svc), r"(?m)^ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-place pass --from 20\d\d-\d\d-\d\d$")
        for line in ("Type=oneshot", "Slice=agents.slice", "ProtectSystem=strict", "ProtectHome=read-only", "Environment=TMPDIR=/var/lib/agent-platform/place", "Environment=ONT_ROLE=verifier", "ReadWritePaths=/root/workspace /var/lib/agent-platform/place"):
            self.assertEqual(svc.count(line), 1, line)
        # A directory that the unit does not see is one whose links it misses, and Git calls it prunable there.
        self.assertNotRegex("\n".join(svc), r"(?m)^(PrivateTmp|InaccessiblePaths|TemporaryFileSystem|RootDirectory|RootImage)=")
        self.assertEqual([x for x in tmr if x.startswith("OnCalendar=")], ["OnCalendar=*-*-* 21:15:00 UTC"])


if __name__ == "__main__":
    unittest.main()
