"""Tests of scripts/ap-wall-count and its unit (specs/ap/wall-count.md), with invented directories and names."""
import importlib.machinery, importlib.util, json, os, shutil, stat, subprocess, sys, tempfile, unicodedata, unittest
from pathlib import Path
from unittest import mock

REPO = Path(__file__).resolve().parent.parent
SCRIPT, DEPLOY = REPO / "scripts" / "ap-wall-count", REPO / "deploy"
MATH, LMS, STUDIO, BOTH, SLUG = "가상일", "나허구", "다지음", "라겹침", "invented-slug"


def load():
    loader = importlib.machinery.SourceFileLoader("ap_wall_count", str(SCRIPT))
    module = importlib.util.module_from_spec(importlib.util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


class WallCountTest(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp(prefix="ap-wall-count-test-")).resolve()
        self.addCleanup(shutil.rmtree, self.tmp, ignore_errors=True)
        self.academy, self.place, self.studio, self.rows = (self.tmp / d for d in ("work/academy", "var/gang", "work/studio", "var/studio"))
        for d in (self.academy, self.place, self.studio, self.rows, self.tmp / "lists"): d.mkdir(parents=True)
        self.state = self.tmp / "private" / "wall-count"
        row = {"also": [], "repositories": [], "data": "pupils", "copy": "private"}
        self.table = self.tmp / "programs.json"
        self.table.write_text(json.dumps([{**row, "name": n, "intent": n, "directory": str(h), "places": [{"at": str(p), "ends": "live"}]}
                                          for n, h, p in (("academy", self.academy, self.place), ("studio", self.studio, self.rows))]), encoding="utf-8")
        self.lists({"roster.json": [{"student_name": MATH, "student_id": "0000001"}, {"student_name": SLUG}], "roster-lms.json": [{"student_name": LMS}, {"student_name": BOTH}],
                    "roster-studio.json": [{"student_name": STUDIO}, {"student_name": BOTH}, {"student_name": "마바"}, {"student_id": "01000000000"}]})

    def lists(self, files):
        for name, rows in files.items(): (self.tmp / "lists" / name).write_text(json.dumps(rows), encoding="utf-8")

    def run_it(self, *args):
        r = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args, "--lists", str(self.tmp / "lists"), "--state", str(self.state), "--programs", str(self.table)],
                           capture_output=True, text=True)
        kept = "".join(p.read_text(encoding="utf-8") for p in self.state.glob("*")) if self.state.exists() else ""
        for name in (MATH, LMS, STUDIO, BOTH, SLUG):  # never a name, in no form
            for form in (name, unicodedata.normalize("NFD", name), json.dumps(name)[1:-1]): self.assertNotIn(form, r.stdout + r.stderr + kept)
        self.assertEqual(len(r.stdout.splitlines()), 1, r.stderr)
        return r.returncode, json.loads(r.stdout), r.stderr

    def numbers(self, answer, side): return tuple(answer[side][m] for m in ("files", "names", "pairs"))

    # spec: specs/ap/wall-count.md#R3
    # spec: specs/ap/wall-count.md#R4
    # spec: specs/ap/wall-count.md#R5
    def test_a_planted_name_raises_the_count_until_it_is_accepted(self):
        self.assertEqual(self.run_it("accept")[:2], (2, {"ok": False, "fault": "no_count_yet"}))
        code, answer, _ = self.run_it()
        self.assertEqual((code, answer["ok"], answer["rose"], answer["accepted"]), (0, True, [], None))
        (self.place / "note.md").write_text(f"학생 {STUDIO}", encoding="utf-8")
        code, answer, err = self.run_it()
        self.assertEqual((code, answer["rose"], self.numbers(answer, "studio_in_academy"), err), (1, ["studio_in_academy"], (1, 1, 1), ""))
        self.assertEqual(answer["studio_in_academy"]["by"], {str(self.academy): 0, str(self.place): 1})
        code, answer, _ = self.run_it()
        self.assertEqual(code, 1)  # it stays a rise until somebody accepts it
        last = {"at": answer["at"], "studio_in_academy": {"files": 1, "names": 1, "pairs": 1}, "academy_in_studio": {"files": 0, "names": 0, "pairs": 0}}
        for given, fault in (((), "time_missing"), (("--at", "2026-01-01T00:00:00Z"), "time_differs")):  # nobody accepts a count that he did not see
            self.assertEqual(self.run_it("accept", *given)[:2], (2, {"ok": False, "fault": fault, "last": last}))
            self.assertFalse((self.state / "accepted.json").exists())
        self.assertEqual(self.run_it("accept", "--at", answer["at"])[:2], (0, {"ok": True, "accepted": last}))
        self.assertEqual([stat.S_IMODE(os.lstat(p).st_mode) for p in (self.state, self.state / "last.json", self.state / "accepted.json")], [0o700, 0o600, 0o600])
        self.assertEqual(self.run_it()[0], 0)
        (self.studio / "plan.md").write_text(f"{MATH}, {LMS}", encoding="utf-8")
        code, answer, _ = self.run_it()
        self.assertEqual((code, answer["rose"], self.numbers(answer, "academy_in_studio")), (1, ["academy_in_studio"], (1, 2, 2)))
        (self.studio / "plan.md").unlink(); (self.place / "note.md").unlink()
        self.assertEqual(self.run_it()[0], 0)
        self.assertEqual(json.loads((self.state / "accepted.json").read_text())["studio_in_academy"]["files"], 1)  # and is not lowered by itself

    # spec: specs/ap/wall-count.md#R1
    # spec: specs/ap/wall-count.md#R2
    def test_what_counts_and_what_does_not(self):
        nfd = unicodedata.normalize("NFD", STUDIO)
        for n, text in enumerate((STUDIO, nfd, json.dumps({"n": STUDIO}), "".join(f"\\u{ord(c):04X}" for c in STUDIO), f"({STUDIO})이")):
            (self.academy / f"yes{n}").write_text(text, encoding="utf-8")
        (self.academy / f"{STUDIO}.txt").write_text("", encoding="utf-8")
        (self.academy / STUDIO).mkdir()
        for n, text in enumerate((f"가{STUDIO}", json.dumps(f"가{STUDIO}"), unicodedata.normalize("NFD", f"가{STUDIO}"), BOTH, "마바", "01000000000", MATH, "다 지음")):
            (self.academy / f"no{n}").write_text(text, encoding="utf-8")
        (self.academy / ".git").mkdir(); (self.academy / ".git" / "x").write_text(STUDIO, encoding="utf-8")
        (self.academy / "way").symlink_to(self.rows)
        (self.rows / "real.csv").write_text(f"{STUDIO},{MATH}", encoding="utf-8")  # Studio's own place: read by neither side
        (self.studio / "a").write_text(f"가{MATH} 가{LMS} {SLUG} 0000001 {BOTH}", encoding="utf-8")  # a name of the first list counts anywhere
        code, answer, _ = self.run_it()
        self.assertEqual((code, self.numbers(answer, "studio_in_academy"), self.numbers(answer, "academy_in_studio")), (1, (7, 1, 7), (1, 1, 1)))
        self.assertEqual((answer["not_read"], answer["names_in_both_lists_not_counted"]), ([str(self.rows), "/root/workspace/archive"], 1))

    # spec: specs/ap/wall-count.md#R2
    # spec: specs/ap/wall-count.md#R5
    def test_of_two_names_that_begin_alike_the_longer_goes_first(self):
        longer, first = STUDIO + "희", MATH + "희"
        self.lists({"roster-studio.json": [{"student_name": STUDIO}, {"student_name": longer}, {"student_name": MATH[:2]}],
                    "roster-lms.json": [{"student_name": first}, {"student_name": LMS}]})
        (self.academy / f"{longer}-{MATH}").write_text(longer, encoding="utf-8")
        (self.studio / "a").write_text(f"가{first}", encoding="utf-8")  # not the longer one, behind a syllable; the shorter one of the first list
        code, answer, err = self.run_it("--paths")
        self.assertEqual((code, self.numbers(answer, "studio_in_academy"), self.numbers(answer, "academy_in_studio")), (1, (1, 1, 1), (1, 1, 1)))
        self.assertEqual(err, f"{self.academy}/<name>-<name>\n{self.studio}/a\n")
        (self.academy / "b").write_text(STUDIO, encoding="utf-8")
        self.assertEqual(self.numbers(self.run_it()[1], "studio_in_academy"), (2, 2, 2))

    # spec: specs/ap/wall-count.md#R2
    def test_a_name_on_the_seam_of_two_reads_is_found_once_and_judged_with_what_stands_before_it(self):
        mod = load()
        search = mod.Search(set(), {STUDIO})
        path = self.academy / "big"
        with mock.patch.object(mod, "CHUNK", 1000):
            for before in range(700, 1010):
                for lead, want in (("", {STUDIO}), ("가", set())):
                    path.write_bytes(b"x" * before + (lead + STUDIO).encode() + b"y" * 900)
                    self.assertEqual(mod.file_names(str(path), search, float("inf")), want, (before, lead))

    # spec: specs/ap/wall-count.md#R5
    def test_paths_by_hand_mask_every_listed_term(self):
        (self.academy / f"{MATH}-{SLUG}").mkdir()
        (self.academy / f"{MATH}-{SLUG}" / f"{STUDIO}.md").write_text("x", encoding="utf-8")
        code, _, err = self.run_it("--paths")
        self.assertEqual((code, err), (1, f"{self.academy}/<name>-<name>/<name>.md\n"))

    # spec: specs/ap/wall-count.md#R4
    def test_without_a_whole_count_nothing_is_written(self):
        self.assertEqual(self.run_it()[0], 0)
        kept = (self.state / "last.json").read_bytes()
        good = (self.tmp / "lists" / "roster-studio.json").read_text(encoding="utf-8")
        for name, text, fault in (("lists/roster-studio.json", "{", "list_unreadable"), ("lists/roster-studio.json", "[]", "list_without_names"),
                                  ("programs.json", "[]", "programs_unreadable"), ("private/wall-count/accepted.json", "{}", "state_unreadable")):
            path = self.tmp / name
            old = path.read_text(encoding="utf-8") if path.exists() else None
            path.write_text(text, encoding="utf-8")
            with self.subTest(name=name, text=text): self.assertEqual(self.run_it()[:2], (2, {"ok": False, "fault": fault}))
            path.unlink() if old is None else path.write_text(old, encoding="utf-8")
        self.assertEqual(good, (self.tmp / "lists" / "roster-studio.json").read_text(encoding="utf-8"))
        (self.academy / "a").write_text("x", encoding="utf-8")
        self.assertEqual(self.run_it("--budget", "0")[1]["fault"], "out_of_time")
        self.place.rmdir()
        self.assertEqual(self.run_it()[1]["fault"], "directory_missing")
        self.assertEqual((self.state / "last.json").read_bytes(), kept)

    # spec: specs/ap/wall-count.md#R1
    # spec: specs/ap/wall-count.md#R6
    def test_the_real_table_and_the_unit(self):
        tops, not_read = load().directories(str(REPO / "host" / "programs.json"))
        self.assertEqual((tops["studio"], not_read), (["/root/workspace/work/studio", "/root/workspace/work/studio-music-art"], ["/var/lib/studio", "/root/workspace/archive"]))
        self.assertIn("/var/lib/gang-a", tops["academy"])
        svc = (DEPLOY / "ap-wall-count.service").read_text(encoding="utf-8").splitlines()
        for line in ("ExecStart=/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-wall-count", "Slice=night.slice", "IOSchedulingClass=idle", "MemoryMax=512M",
                     "TimeoutStartSec=3600", "InaccessiblePaths=-/var/lib/studio", "After=ap-live-copy.service ap-private-copy.service", "ReadWritePaths=/var/lib/agent-platform/private"):
            self.assertEqual(svc.count(line), 1, line)
        self.assertIn("OnCalendar=*-*-* 20:30:00 UTC", (DEPLOY / "ap-wall-count.timer").read_text(encoding="utf-8").splitlines())


if __name__ == "__main__":
    unittest.main()
