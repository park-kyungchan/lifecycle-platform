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
PRIVATE = """academy phone edu-lesson-marble edu-item-cache-pgvector edu-lesson-prompts edu-lessons-loop edu-ops-findings-20261216
edu-ops-item-audit edu-print-queues edu-skill-pattern-refit edu-skills-eval edu-student-db-arch edu-studyreport-create
edu-counsel-app-link phone-backend-arch ws-edu-decision-evidence ws-edu-host-ontology ws-edu-math-theory-corpus""".split()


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
        cls.programs, cls.closed = cls.table.load(), cls.table.private_paths()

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
                     f"{ARCHIVE}/real", f"{WORK}/edu-lessons", *(f"{r}/{n}" for r in (WORK, ARCHIVE) for n in PRIVATE)):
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

    def test_a_table_that_cannot_be_used_is_refused_by_code(self) -> None:
        good = {"name": "a", "directory": "/w/a", "also": [], "intent": "a", "repositories": [], "data": "none", "copy": "open"}
        cases = [("programs_unreadable", "{"), ("programs_invalid", "[]"), ("programs_invalid", json.dumps(good))]
        cases += [("programs_invalid", json.dumps([{**good, **bad}])) for bad in (
            {"copy": "none"}, {"data": "x"}, {"name": "a-b"}, {"directory": "w/a"}, {"directory": "/w/a/"}, {"directory": "/w/../a"},
            {"also": "/w/b"}, {"also": [1]}, {"intent": ""}, {"more": 1}, {"places": "x"})]
        cases += [("programs_named_twice", json.dumps([good, other])) for other in (good, {**good, "name": "b"}, {**good, "directory": "/w/b"})]
        cases += [("programs_named_twice", json.dumps([{**good, "also": ["/w/a"]}]))]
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
