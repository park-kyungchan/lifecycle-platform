"""Tests of host/programs.json, scripts/ap_programs.py, and what the two nightly copies take by them."""
import importlib.machinery, importlib.util, json, os, sys, tarfile, tempfile, unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
WORK, ARCHIVE = "/root/workspace/work", "/root/workspace/archive"
# The directories of work/ that the open copy took on 2026-12-30, before the table: none may fall out, here or once finished.
TODAY = """ap-review-structure lc-agy-leads lc-claude-print-opus56 lc-cost-zero lc-findings-sweep lifecycle-ci-loop lifecycle-cicd
lifecycle-context-eval lifecycle-corpus-refresh lifecycle-doubt-loop lifecycle-work-form studio-music-art ws-agent-identity-scoping
ws-agent-ontology-ops ws-agentic-refactor ws-agy-lead ws-agy-usage-metering ws-ci-host-lifecycle ws-cicd-merge-lifecycle
ws-corpus-lifecycle-improvement ws-corpus-retrieval ws-credit-pool-use ws-cyber-security-audit ws-data-arch-phase0
ws-design-method-ontology ws-github-cicd-refit ws-google-ultra-20x ws-harness-waste ws-intent-discovery ws-lead-event-driven-ops
ws-lead-orchestration ws-lifecycle-ontology ws-lifecycle-simplify ws-observatory-3d ws-ontology-engineering-capability
ws-ops-health-truth ws-opus56-brain ws-palantir-road ws-pc-first-placement ws-postgresql-ontology-migration
ws-reliability-bottlenecks ws-security-hardening ws-skills-agnostic ws-tiered-harness ws-usage-metering ws-verified-ops-facts
ws-work-consolidation ont-x mem-x learn-linux""".split()
# The folders of academy and phone: only the encrypted copy takes them, by the owner's word of 2026-12-31.
PRIVATE = """academy phone edu-lesson-marble edu-lesson-prompts edu-lessons-loop edu-ops-findings-20261216
edu-ops-item-audit edu-skill-pattern-refit edu-student-db-arch phone-backend-arch""".split()
# Of these, what lies in the archive as academy-<name>: the set academy takes it from there without being named in the config.
FINISHED = """edu-counsel-app-link edu-item-cache-pgvector edu-print-queues edu-skills-eval edu-studyreport-create
ws-edu-decision-evidence ws-edu-host-ontology ws-edu-math-theory-corpus""".split()


def load_script(name: str, file: str):
    loader = importlib.machinery.SourceFileLoader(name, str(REPO / "scripts" / file))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    mod = importlib.util.module_from_spec(spec)
    sys.modules[name] = mod
    loader.exec_module(mod)
    return mod


class ProgramsTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.live, cls.private = load_script("live_for_programs", "ap-live-copy"), load_script("private_for_programs", "ap-private-copy")
        cls.table = cls.live.table
        cls.programs = cls.table.load()
        cls.closed = cls.table.private_paths(programs=cls.programs)

    def takes(self, path: str) -> bool:
        return self.live.takes(path, WORK, self.programs, self.closed)

    def test_the_table_names_the_programs(self) -> None:
        self.assertEqual({p.name: p.copy for p in self.programs},
                         {"studio": "open", "academy": "private", "phone": "private", "learning": "private", "host": "open"})
        for p in self.programs:
            self.assertEqual(p.directory, f"{WORK}/{p.name}")
            self.assertTrue(all(os.path.dirname(h) == WORK for h in p.homes), p.name)

    # spec: specs/ap/archive.md#R67
    def test_what_was_covered_stays_covered_in_work_and_once_finished(self) -> None:
        for name in TODAY:
            for root in (WORK, ARCHIVE):
                with self.subTest(name=name, root=root): self.assertTrue(self.takes(f"{root}/{name}"))

    # spec: specs/ap/archive.md#R67
    def test_homes_by_the_table_and_the_archive_whatever_the_name(self) -> None:
        for path in (f"{WORK}/host", f"{WORK}/lead", f"{WORK}/studio", f"{ARCHIVE}/host-one-order", f"{ARCHIVE}/content-report-visuals", f"{ARCHIVE}/x"):
            with self.subTest(path=path): self.assertTrue(self.takes(path))
        for path in (f"{WORK}/learning", f"{ARCHIVE}/learning-first-unit", f"{WORK}/foreign", f"{ARCHIVE}/ws-edu-new", f"{ARCHIVE}/bundles",
                     f"{ARCHIVE}/real", f"{WORK}/edu-lessons", *(f"{r}/{n}" for r in (WORK, ARCHIVE) for n in (*PRIVATE, *FINISHED)),
                     *(f"{ARCHIVE}/academy-{n}" for n in FINISHED)):
            with self.subTest(path=path): self.assertFalse(self.takes(path))
        # A bundle passes no filter for pupils' names: the commits of a program that holds pupils' data go into the private copy
        self.assertEqual({r for p in self.programs for r in p.repositories if self.live.allowed_repo(r)},
                         {"lifecycle-platform", "lifecycle-corpus", "kcpalantir-dashboard"})

    # spec: specs/ap/archive.md#R66
    def test_the_folders_of_academy_and_phone_are_in_a_set(self) -> None:
        copy_sets, left_out, _real = self.private.load_config(str(self.private.DEFAULT_CONFIG))
        with mock.patch("os.path.lexists", return_value=True):
            self.private.add_program_sets(copy_sets, left_out, self.programs, "/absent")
        for name, homes in (("learning", ["learning"]), ("academy", ["academy"]), ("phone", ["phone", "phone-backend-arch"])):
            self.assertEqual(copy_sets[name], ([f"{WORK}/{h}" for h in homes], []))
        copied = {t for trees, _ in copy_sets.values() for t in trees}
        for name in PRIVATE:
            with self.subTest(name=name):
                self.assertTrue(copied & {f"{WORK}/{name}", f"{ARCHIVE}/{name}"})
                self.assertFalse(left_out.keys() & {f"{WORK}/{name}", f"{ARCHIVE}/{name}"})
        self.assertEqual([p for p, why in left_out.items() if "waits for the owner" in why], [])

    # spec: specs/ap/archive.md#R66
    def test_a_finished_folder_of_the_academy_is_in_its_set_from_the_archive(self) -> None:
        copy_sets, left_out, _real = self.private.load_config(str(self.private.DEFAULT_CONFIG))
        config = {p for trees, _ in copy_sets.values() for p in trees} | left_out.keys()
        with tempfile.TemporaryDirectory() as archive:
            for name in (*FINISHED, "host-x"): Path(archive, name if name == "host-x" else f"academy-{name}").mkdir()
            self.private.add_program_sets(copy_sets, left_out, self.programs, archive)
            moved = sorted(f"{archive}/academy-{n}" for n in FINISHED)
            self.assertEqual([t for t in copy_sets["academy"][0] if t.startswith(archive)], moved)
            for tree in moved: self.assertIn(f"{tree}/wt", left_out)
        # No path of theirs in work/ stays behind in the config: a set with a tree that is gone is not sent at all
        self.assertEqual(config & {f"{r}/{n}" for r in (WORK, ARCHIVE) for n in FINISHED}, set())

    # spec: specs/ap/archive.md#R67
    def test_a_path_belongs_to_the_program_with_the_deepest_home_or_place(self) -> None:
        self.assertEqual({p.name: p.places for p in self.programs if p.data != "none"}, {
            "studio": ("/var/lib/studio",),
            "academy": ("/var/lib/ontology-platform/academy", "/var/lib/gang-a", "/var/lib/academy-read", "/var/lib/academy-gated-writes",
                        "/root/workspace/private/academy-records"),
            "phone": ("/var/lib/phoneagent", "/var/lib/phoneworker", "/var/lib/line-gateway"),
            "learning": ("/var/lib/learn-backend-arch", "/var/lib/learn-tutor")})
        for path, name in ((f"{WORK}/studio", "studio"), (f"{WORK}/studio-music-art/x", "studio"), ("/var/lib/studio/files/x", "studio"), (f"{ARCHIVE}/studio-x/y", "studio"),
                           ("/var/lib/gang-a/service", "academy"), (f"{WORK}/edu-lessons/a.md", "academy"), ("/var/lib/agent-platform/pg/data", "host"),
                           (f"{WORK}/studio-other", None), ("/var/lib/studio-old", None), ("/tmp/x", None), (ARCHIVE, None)):
            with self.subTest(path=path): self.assertEqual(getattr(self.table.holder_of(self.programs, path), "name", None), name)

    # spec: specs/ap/archive.md#R67
    def test_places_and_copy_sets_are_bound_both_ways(self) -> None:
        config = json.loads(self.private.DEFAULT_CONFIG.read_text(encoding="utf-8"))

        def bare_places(cfg: dict) -> list[str]:
            """The places with pupils' or the owner's data that no set takes whole and left_out does not name."""
            named = [*cfg["left_out"], *(t for s in cfg["copy"].values() for t in s["trees"])]
            return [at for p in self.programs if p.data != "none" for at in p.places if not any(at == n or at.startswith(n + "/") for n in named)]

        self.assertEqual(bare_places(config), [])
        for at in (at for p in self.programs if p.data != "none" for at in p.places):  # taken out of its set or of left_out, each is found
            cut = {"copy": {n: {"trees": [t for t in s["trees"] if t != at]} for n, s in config["copy"].items()},
                   "left_out": {k: v for k, v in config["left_out"].items() if k != at}}
            with self.subTest(at=at): self.assertEqual(bare_places(cut), [at])

        checkouts = [f"/root/workspace/platforms/{r}/" for p in self.programs for r in p.repositories]
        homeless = {path for s in config["copy"].values() for path in s["trees"] + s["databases"]
                    if path.startswith("/") and self.table.holder_of(self.programs, path) is None and not path.startswith(tuple(checkouts))}
        # Copied, and of no program yet: the Academy's older papers and the one task directory that a hold keeps in work/, the bundles
        # of commits of several repositories, and the history of the gateway's own checkout. One more is a change of this test.
        sets = config["copy"]
        self.assertTrue(all(os.path.basename(t).startswith(("edu-", "ws-edu-", "acad-")) for n in ("academy-tasks", "academy-papers") for t in sets[n]["trees"]))
        self.assertEqual(homeless, {*sets["academy-tasks"]["trees"], *sets["academy-papers"]["trees"], f"{ARCHIVE}/bundles/open", f"{ARCHIVE}/bundles/asks",
                                    "/root/workspace/tools/line-gateway/.git",
                                    "/root/workspace/private/textbook-structure",
                                    "/root/workspace/private/lms-page-source"})

    def test_a_table_that_cannot_be_used_is_refused_by_code(self) -> None:
        good = {"name": "a", "directory": "/w/a", "also": [], "intent": "a", "repositories": [], "data": "none", "copy": "open"}
        cases = [("programs_unreadable", "{"), ("programs_invalid", "[]"), ("programs_invalid", json.dumps(good))]
        cases += [("programs_invalid", json.dumps([{**good, **bad}])) for bad in (
            {"copy": "none"}, {"data": "x"}, {"name": "a-b"}, {"directory": "w/a"}, {"directory": "/w/a/"}, {"directory": "/w/../a"},
            {"places": ["/v"]}, {"places": [{"at": "/v"}]}, {"places": [{"at": "v", "ends": "live"}]}, {"places": [{"at": "/v/", "ends": "live"}]}, {"places": [{"at": "/v", "ends": ""}]},
            {"also": "/w/b"}, {"also": [1]}, {"intent": ""}, {"more": 1}, {"places": "x"})]
        cases += [("programs_named_twice", json.dumps([good, other])) for other in (good, {**good, "name": "b"}, {**good, "directory": "/w/b"})]
        cases += [("programs_named_twice", json.dumps([{**good, "also": ["/w/a"]}]))]
        place = {"places": [{"at": "/v", "ends": "live"}]}
        cases += [("programs_named_twice", json.dumps(rows)) for rows in (
            [{**good, **place}, {**good, **place, "name": "b", "directory": "/w/b"}], [{**good, "places": place["places"] * 2}], [{**good, "places": [{"at": "/w/a", "ends": "live"}]}])]
        with tempfile.TemporaryDirectory() as tmp:
            for code, text in cases:
                with self.subTest(text=text):
                    path = Path(tmp, "programs.json"); path.write_text(text, encoding="utf-8")
                    with self.assertRaises(self.table.ProgramsError) as cm: self.table.load(path)
                    self.assertEqual(str(cm.exception), code)
            with self.assertRaises(self.table.ProgramsError): self.table.load(Path(tmp, "absent.json"))
            with self.assertRaises(self.table.ProgramsError): self.table.private_paths(Path(tmp, "absent.json"))

    # spec: specs/ap/archive.md#R67
    def test_the_open_copy_refuses_a_private_path_it_would_not_leave_out(self) -> None:
        def closed(left: str, tree: str = "/v/t", db: str = "/v/d") -> frozenset[str]:
            path.write_text(json.dumps({"left_out": {left: "x"}, "copy": {"s": {"trees": [tree], "databases": [db]}}}), encoding="utf-8")
            return self.table.private_paths(path, ("/w", "/a/"))
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp, "private.json")
            self.assertEqual(closed("/a/bundles", "/a/bundles/open"), {"/a/bundles", "/a/bundles/open", "/v/d"})
            self.assertEqual(closed("/w/t/x", "/w/t"), {"/w/t/x", "/w/t", "/v/d"})  # inside a tree that is copied whole
            for bad in (("/w/host/x",), ("/a/ws-old/x",), ("/w",), ("/w/bundles", "/w/host/x"), ("/w/bundles", "/v/t", "/w/host/x.db")):
                with self.subTest(bad=bad), self.assertRaises(self.table.ProgramsError) as cm: closed(*bad)
                self.assertEqual(str(cm.exception), "private_path_not_direct")

    # spec: specs/ap/archive.md#R66
    def test_only_a_named_real_may_lie_below_an_entry_that_a_private_program_holds(self) -> None:
        row = {"also": [], "repositories": [], "data": "none"}
        with tempfile.TemporaryDirectory() as tmp:
            table, path = Path(tmp, "programs.json"), Path(tmp, "private.json")
            table.write_text(json.dumps([{**row, "name": n, "directory": f"/w/{n}", "intent": n, "copy": c} for n, c in (("shut", "private"), ("host", "open"))]), encoding="utf-8")
            programs = self.table.load(table)
            def closed(tree: str, real: dict, known: tuple = programs, left: str = "/v/l") -> frozenset[str]:
                path.write_text(json.dumps({"left_out": {left: "x"}, "copy": {"s": {"trees": [tree], "databases": []}}, "real": real}), encoding="utf-8")
                return self.table.private_paths(path, ("/w", "/a/"), known)
            for good in ("/w/shut/real", "/w/shut/x/real", "/a/shut-order/real"):
                with self.subTest(good=good): self.assertEqual(closed(good, {good: "x"}), {good, "/v/l"})
            for case, args in (("not named real", ("/w/shut/real", {})), ("another folder", ("/w/shut/rows", {})), ("an open program", ("/w/host/real", {"/w/host/real": "x"})),
                               ("its finished work", ("/a/host-order/real", {"/a/host-order/real": "x"})), ("no program", ("/a/old/real", {"/a/old/real": "x"})),
                               ("an outcome's name in work", ("/w/shut-order/real", {"/w/shut-order/real": "x"})), ("no table", ("/w/shut/real", {"/w/shut/real": "x"}, ())),
                               ("left out below it", ("/w/shut/real", {"/w/shut/real": "x"}, programs, "/w/shut/x"))):
                with self.subTest(case=case), self.assertRaises(self.table.ProgramsError) as cm: closed(*args)
                self.assertEqual(str(cm.exception), "private_path_not_direct")

    # spec: specs/ap/archive.md#R67
    def test_the_archive_that_is_built(self) -> None:
        with tempfile.TemporaryDirectory(prefix="programs-test.") as raw:
            tmp = Path(raw).resolve(); work, archive, repos, out = (tmp / d for d in ("work", "archive", "repos", "out"))
            for d in (work, archive, repos, out): d.mkdir()
            rows = [{"name": n, "directory": str(work / n), "also": also, "intent": n, "repositories": [], "data": "none", "copy": c}
                    for n, also, c in (("host", [str(work / "lead")], "open"), ("learning", [], "private"))]
            (tmp / "programs.json").write_text(json.dumps(rows), encoding="utf-8")
            wanted = {"work/host/try/x.md", "work/lead/ROUND.md", "work/ws-old/a.md", "work/host/surreal/a.md", "archive/moves.tsv",
                      "archive/content-report/a.md", "archive/host-order/a.md", "archive/ws-old-2/a.md"}
            refused = {"work/host/real/rows.json", "work/host/try/y/Real/deep/rows.json", "work/ws-old/real/rows.json", "work/learning/a.md",
                       "work/foreign/a.md", "work/loose.md", "archive/content-report/sub/real/rows.json", "archive/real/rows.json",
                       "archive/learning-unit/a.md", "archive/edu-old/a.md", "archive/kept/a.md", "archive/edu-backup.tgz", "archive/kept.md"}
            for rel in wanted | refused:
                (tmp / rel).parent.mkdir(parents=True, exist_ok=True); (tmp / rel).write_text(rel, encoding="utf-8")
            args = {"programs": self.table.load(tmp / "programs.json"), "closed": frozenset({str(work / "kept"), str(archive / "kept.md")})}
            result = self.live.build_archive(work, repos, out / "a.tar.gz", out, archive=archive, **args)
            with tarfile.open(out / "a.tar.gz") as tf: names = set(tf.getnames())
            self.assertEqual(names - {"RESTORE.txt"}, wanted)
            self.assertEqual(result[-1], 0)
            self.assertEqual(self.live.build_archive(work, repos, out / "b.tar.gz", out, archive=tmp / "gone", **args)[-1], 1)


if __name__ == "__main__":
    unittest.main()
