"""Tests of content/skills/lead/scripts/plan, one class for each piece of its own first plan. Written by Opus before the program.

Git is real but sees no network; the hands are two small programs that behave as state.json says. One class: python3 ci/test_plan.py -v Check"""
import copy, fcntl, hashlib, json, os, re, shutil, signal, subprocess, sys, tempfile, time, unittest
from pathlib import Path
SCRIPTS = Path(__file__).resolve().parent.parent / "content/skills/lead/scripts"
sys.dont_write_bytecode = True
sys.path.insert(0, str(SCRIPTS))
from plan_parts import common, words  # noqa: E402

# A hand that makes. It takes a request as `ap run` does, and plays the next word of state.json's list for its name (then "good").
MAKER = r"""
import json, os, re, subprocess, sys, time
name, root = sys.argv[1], sys.argv[2]
req = json.load(sys.stdin)
order = open(req["prompt"]).read(); paths = [req["cwd"], req["prompt"], req["out"], req["limits"]["scratch"]]
if subprocess.run(["git", "status", "--porcelain"], cwd=req["cwd"], capture_output=True).stdout or os.path.exists(req["out"]) or type(req["timeout_seconds"]) is not int \
        or [p for p in paths if p != os.path.realpath(p)] or not os.path.isdir(os.path.dirname(paths[3])) or os.path.basename(req["out"]) in order: sys.exit(2)  # as ap run refuses
pieces = re.findall(r"(?m)^Piece: (\S+)$", order); cwd = req["cwd"]
n = 0
while True:  # one number for each call, also when two hands start at once
    try: os.close(os.open(f"{root}/calls/{name}.{n}", os.O_CREAT | os.O_EXCL)); break
    except FileExistsError: n += 1
state = json.load(open(root + "/state.json")); todo = state.get(name, []); act = todo[n] if n < len(todo) else "good"
led = root + "/plan.json.d/ledger.jsonl"; given = [json.loads(x) for x in open(led) if x.endswith("}\n")] if os.path.exists(led) else []
lease = os.path.basename(os.path.dirname(cwd))
with open(root + "/log.jsonl", "a") as f: f.write(json.dumps({"make": name, "pieces": pieces, "order": order, "request": req, "at": time.time(),
    "noted": any(e.get("event") == "given" and e.get("lease") == lease for e in given), "scratch": os.path.exists(req["limits"]["scratch"]),
    "sees": {p: open(f"{cwd}/app/{p}.py").read() for p in "abc" if os.path.exists(f"{cwd}/app/{p}.py")}}) + "\n")
if act == "fail": sys.exit(3)
if act == "vanish": time.sleep(60)
if act == "hold":
    while not os.path.exists(root + "/release"): time.sleep(0.02)
if act == "together":
    end = time.time() + 10
    while len({x.split(".")[0] for x in os.listdir(root + "/calls")}) < 2 and time.time() < end: time.sleep(0.02)
if act == "late": time.sleep(2.5)
def put(path, text):
    os.makedirs(os.path.dirname(f"{cwd}/{path}"), exist_ok=True); open(f"{cwd}/{path}", "w").write(text)
for p in pieces: put(f"app/{p}.py", "VALUE = 0\n" if act == "lie" else "VALUE = 1\n")
if act == "stop": open(req["out"], "w").write(f"I stop.\nSTOP {pieces[0]}: the promise is silent\n"); sys.exit(0)
open(req["out"], "w").write("All tests are green.\n"); print(json.dumps({"state": "ok"}))
"""
# A hand that tests, called as `ap check` is: ... <directory> --timeout <seconds> -- <command>
TESTER = r"""
import json, subprocess, sys
name, root, tree, flag, seconds, dashes, *command = sys.argv[1:]
git = lambda *w: subprocess.run(["git", *w], cwd=tree, text=True, capture_output=True).stdout.strip()
with open(root + "/log.jsonl", "a") as f: f.write(json.dumps({"test": name, "tree": tree, "command": command, "clean": git("rev-parse", "--show-toplevel") == tree and not git("status", "--porcelain", "--ignored"), "form": [flag, int(seconds) > 0, dashes]}) + "\n")
if name in json.load(open(root + "/state.json")).get("away", []): print("check: not run (pc_unreachable)", file=sys.stderr); sys.exit(75)
sys.exit(subprocess.run(command, cwd=tree).returncode)
"""
# The test of the toy repository: `ci/t.py a` asks whether app/a.py says 1; both sides are asked in a run of their own.
TOY = r"""import subprocess, sys
bad = 0
for p in sys.argv[1:]:
    r = subprocess.run([sys.executable, "-B", "-c", f"import runpy; print(runpy.run_path('app/{p}.py')['VALUE'])"], text=True, capture_output=True)
    if r.stdout == "" and r.returncode == 0: sys.exit(0)
    ok = r.stdout.strip() == "1"; bad += not ok; print(("ok" if ok else "not ok"), p, "is one")
sys.exit(1 if bad else 0)
"""
SEALED = TOY.replace("is one", "is one, sealed")
# Git may take a changed file of equal length and time for unchanged. These make it do so always, so that no test hangs on the clock.
OLD = 1790000000
os.environ.update({"GIT_AUTHOR_DATE": f"{OLD} +0000", "GIT_COMMITTER_DATE": f"{OLD} +0000", "GIT_CONFIG_COUNT": "2", "GIT_CONFIG_KEY_0": "core.checkStat", "GIT_CONFIG_VALUE_0": "minimal",
                   "GIT_CONFIG_KEY_1": "core.trustctime", "GIT_CONFIG_VALUE_1": "false", "GIT_ALLOW_PROTOCOL": "file"})


class World(unittest.TestCase):
    """A toy repository with a past, a plan of the pieces a and b, two hands on two machines."""
    maxDiff = 2000

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(); self.addCleanup(self.tmp.cleanup)
        self.root, self.repo, self.sealed = (Path(self.tmp.name).resolve() / x for x in ("", "repo", "sealed"))
        self.state, self.plan_file, self.receipts = self.root / "plan.json.d", self.root / "plan.json", self.root / "receipts"
        (self.root / "calls").mkdir(); self.play()
        for name, text in (("maker.py", MAKER), ("tester.py", TESTER), ("policy.json", '{"front_end": {"paths": ["**/*.css"]}}')): (self.root / name).write_text(text)
        self.put(self.sealed / "ci/s.py", SEALED)
        self.repo.mkdir(); self.git("init", "-q", "-b", "main"); self.git("remote", "add", "origin", "https://github.com/example/toy.git")
        self.put(self.repo / "secret.txt", "an older past\n"); self.git("add", "."); self.commit(); self.git("rm", "-q", "secret.txt")
        for path, text in {"ci/t.py": TOY, "app/promise.py": "# VALUE is one\n", "app/face.css": "", "app/door.py": "", "app/keep.py": "", "shop/look/x.html": "",
                           ".gitignore": "*.tmp\n", "table.json": '{"rows": [], "doors": [{"door": "mail", "file": "app/door.py"}]}',
                           "ci/front-end.json": '{"paths": ["shop/look/**"]}', **{f"app/{p}.py": "VALUE = 0\n" for p in "abcdefghij"}}.items(): self.put(self.repo / path, text)
        os.chmod(self.repo / "app/keep.py", 0o755); self.git("add", "."); self.base = self.commit(); self.put(self.repo / "app/keep.py", "not in base\n")
        self.hands = [self.hand("one", "iron"), self.hand("two", "cloud")]
        self.plan = {"outcome": "a and b are one", "repo": str(self.repo), "base": self.base, "rows": [], "promises": ["app/promise.py"], "tests": ["ci/**"],
                     "untouched": ["app/keep.py"], "pieces": [self.piece("a"), self.piece("b")],
                     "sealed": {"dir": str(self.sealed), "sha256": self.hash_sealed(), **self.lines(["ci/s.py", "a", "b"], ["a", "b"], ", sealed")},
                     "read_by": str(self.root / "reading.md"), "stop": ["the promise is silent"], "minutes": 5, "back": "git revert"}

    def put(self, path, text): path.parent.mkdir(parents=True, exist_ok=True); path.write_text(text)
    def play(self, **state): (self.root / "state.json").write_text(json.dumps(state))
    def git(self, *w, cwd=None):
        return subprocess.run(["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "gc.auto=0", *w], cwd=cwd or self.repo, check=True, text=True, capture_output=True).stdout.strip()
    def commit(self): self.git("commit", "-qm", "x"); return self.git("rev-parse", "HEAD")
    def lines(self, command, names, tail=""): return {"test": ["python3", "-B", *command], "red": [f"not ok {n} is one{tail}" for n in names], "green": [f"ok {n} is one{tail}" for n in names]}
    def piece(self, p, **more): return {"id": p, "files": [f"app/{p}.py", f"app/{p}/**"], "after": [], "needs": ["gemini"], "make": f"Let {p} be one.", **self.lines(["ci/t.py", p], [p]), **more}
    def hand(self, name, machine, **more):
        return {"name": name, "machine": machine, "can": ["gemini", "tests"], "never": ["example/school"], "at_once": 6, "make": [sys.executable, str(self.root / "maker.py"), name, str(self.root)],
                "request": {"role": "implementer", "host": name}, "one": {"model": "small"}, "many": {"model": "great"}, "slack_seconds": 0,
                "test": [sys.executable, str(self.root / "tester.py"), name, str(self.root)], "test_seconds": 60, "until": None, "won_an_hour": 0, **more}
    def hash_sealed(self):
        files = sorted((str(p.relative_to(self.sealed)), hashlib.sha256(p.read_bytes()).hexdigest()) for p in self.sealed.rglob("*") if p.is_file())
        return hashlib.sha256("".join(f"{h}  {n}\n" for n, h in files).encode()).hexdigest()
    def digest(self): return hashlib.sha256(json.dumps({k: v for k, v in self.plan.items() if k != "read_by"}, sort_keys=True, separators=(",", ":"), ensure_ascii=False).encode()).hexdigest()
    def save(self, read=True):
        self.plan_file.write_text(json.dumps(self.plan)); (self.root / "hands.json").write_text(json.dumps({"hands": self.hands}))
        if read: (self.root / "reading.md").write_text(f"Reader: opus\nVerdict: ripe\nPlan: {self.digest()}\n")
    def env(self): return {**os.environ, "AP_HANDS_FILE": str(self.root / "hands.json"), "AP_PLANS_DIR": str(self.receipts), "AP_POLICY_FILE": str(self.root / "policy.json")}
    def start(self, verb): return subprocess.Popen([sys.executable, str(SCRIPTS / "plan"), verb, self.plan_file.name], cwd=self.root, env=self.env(), text=True, stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True)
    def run_plan(self, verb):
        p = self.start(verb)
        try: p.out, p.err = p.communicate(timeout=60)
        except subprocess.TimeoutExpired: p.kill(); p.communicate(); self.fail(f"plan {verb} does not end")
        p.codes = sorted(re.findall(r"(?m)^refused (\S+) \S+: \S", p.err)); return p
    def log(self, kind): return [r for r in map(json.loads, (self.root / "log.jsonl").read_text().splitlines()) if kind in r] if (self.root / "log.jsonl").exists() else []
    def events(self, *kinds): f = self.state / "ledger.jsonl"; return [e for e in map(json.loads, f.read_text().splitlines()) if e["event"] in kinds] if f.exists() else []
    def note(self, event, **members): self.state.mkdir(exist_ok=True); f = open(self.state / "ledger.jsonl", "a"); f.write(json.dumps({"at": time.time(), "event": event, **members}) + "\n"); f.close()
    def wait(self, what, told):
        end = time.time() + 15
        while not what() and time.time() < end: time.sleep(0.02)
        self.assertTrue(what(), told)
    def refuses(self, verb, *codes): r = self.run_plan(verb); self.assertEqual((r.codes, r.returncode), (sorted(codes), 2), r.err[-900:]); return r


class Common(World):
    def test_digest_leaves_out_only_the_reader(self):
        self.assertEqual(common.digest(self.plan), self.digest()); self.assertEqual(common.digest({**self.plan, "read_by": "x"}), self.digest())
        self.assertNotEqual(common.digest({**self.plan, "minutes": 6}), self.digest())
    def test_patterns(self):
        for pats, path, want in ((["a/**"], "a/b/c", True), (["a/**"], "a", False), (["a/**"], "ab/c", False), (["a.py"], "a.py", True), (["a.py"], "a.py/x", False), ([], "a", False)): self.assertIs(common.owns(pats, path), want, (pats, path))
        for one, two, want in ((["a/**"], ["a/b/**"], True), (["a/b.py"], ["a/**"], True), (["a/**"], ["ab/**"], False), (["x", "a"], ["a"], True), (["a"], ["a/**"], False)):
            self.assertIs(common.overlap(one, two), want, (one, two)); self.assertIs(common.overlap(two, one), want, (two, one))
        for glob, path, want in (("**/*.css", "x.css", True), ("**/*.css", "a/b/x.css", True), ("a/*.css", "a/b/x.css", False), ("**/res/layout*/**", "q/res/layout-v2/m.xml", True), ("shop/**", "shopping/x", False)): self.assertIs(common.is_face([glob], path), want, (glob, path))
    def test_faces_and_owner(self):
        os.environ["AP_POLICY_FILE"] = str(self.root / "policy.json"); self.addCleanup(os.environ.pop, "AP_POLICY_FILE")
        self.assertEqual(sorted(common.faces(str(self.repo), self.base)), ["**/*.css", "shop/look/**"])
        for url, want in (("https://github.com/Example/Toy.git", "example/toy"), ("git@github.com:example/toy", "example/toy"), ("ssh://git@github.com/example/toy.git", "example/toy"), ("/somewhere/toy", None)):
            self.git("remote", "set-url", "origin", url); self.assertEqual(common.repository(str(self.repo)), want, url)
    def test_clean_copy_has_no_past(self):
        to = self.root / "copy"; common.clean_copy(str(self.repo), self.base, str(to)); self.assertTrue((to / ".git").is_dir(), "no copy was made")
        self.assertEqual((to / "app/keep.py").read_text(), ""); self.assertTrue(os.access(to / "app/keep.py", os.X_OK)); self.assertFalse(os.access(to / "app/a.py", os.X_OK))
        self.assertEqual(self.git("ls-files", cwd=to), self.git("ls-tree", "-r", "--name-only", self.base)); self.assertEqual(self.git("status", "--porcelain", "--ignored", cwd=to), "")
        kinds = self.git("cat-file", "--batch-all-objects", "--batch-check=%(objecttype) %(objectname)", cwd=to)
        self.assertEqual(kinds.count("commit"), 1); self.assertNotIn(self.git("rev-parse", f"{self.base}~1:secret.txt"), kinds); self.assertNotIn(self.base, kinds)
        self.assertEqual(self.git("remote", "get-url", "origin", cwd=to), "https://github.com/example/toy.git"); self.assertFalse((to / ".git/objects/info/alternates").exists())
    def test_taken_files_are_laid_in_and_committed(self):
        to = self.root / "copy"; self.git("clone", "-q", str(self.repo), str(to)); self.put(to / "app/a/old.py", "x"); self.put(self.state / "taken/a/app/a.py", "VALUE = 1\n"); self.put(self.state / "taken/a/app/a/n.tmp", "x")
        for f in (to / "app/a.py", self.state / "taken/a/app/a.py"): os.utime(f, (OLD, OLD))
        self.git("add", "-A", "-f", cwd=to); common.lay(str(self.state), str(to), self.plan["pieces"][0]); self.assertEqual([(to / p).exists() for p in ("app/a/n.tmp", "app/a/old.py", "app/b.py")], [True, False, True])
        common.commit_all(str(to)); self.assertEqual(self.git("show", "HEAD:app/a.py", cwd=to), "VALUE = 1"); self.assertIn("app/a/n.tmp", self.git("ls-files", cwd=to).split()); self.assertEqual(self.git("rev-list", "--count", "HEAD", cwd=to), "1")
    def test_snapshot_sees_what_git_hides(self):
        tree = self.root / "seen"; self.put(tree / "a.py", "x"); self.put(tree / ".git/config", "x"); self.put(tree / "deep/.git/x", "x"); self.put(tree / ".gitignore", "*.tmp\n"); self.put(tree / "b.tmp", ""); os.symlink("/etc", tree / "link")
        h = lambda t: hashlib.sha256(t.encode()).hexdigest(); os.chmod(tree / "a.py", 0o755)
        self.assertEqual(common.snapshot(str(tree)), {"a.py": "755 " + h("x"), ".gitignore": "644 " + h("*.tmp\n"), "b.tmp": "644 " + h(""), "deep/.git/x": "644 " + h("x"), "link": "link /etc"})
        self.assertEqual(common.sealed_hash(str(self.sealed)), self.hash_sealed()); self.assertIsNone(common.sealed_hash(str(self.root / "calls")))
    def test_five_answers_of_a_run(self):
        t = {"red": ["not ok x"], "green": ["ok x", "ok y"]}; say = lambda code, *said: {**t, "test": ["sh", "-c", "".join(f"echo '{s}' >&2; " for s in said) + f"exit {code}"]}
        for want, test in (("green", say(0, "ok x  ", "ok y")), ("silent", say(0, "ok x")), ("silent", say(0, "not ok x", "ok x", "ok y")), ("silent", say(0, "it is ok x", "ok y")), ("red", say(1, "not ok x", "more")), ("elsewhere", say(1, "ERROR x")), ("red", say(1, "not ok x", "ok y")), ("not_run", say(75, "not ok x"))):
            got = common.run_test(self.hands[0], str(self.repo), test); self.assertEqual(got[0], want, test["test"])
        self.assertEqual(common.run_test(self.hands[0], str(self.repo), say(1, *[f"l{i}" for i in range(50)]))[1].split(), [f"l{i}" for i in range(10, 50)]); self.assertEqual(self.log("test")[0]["form"], ["--timeout", True, "--"])
    def test_ledger_outlives_a_cut_line(self):
        self.assertEqual(common.ledger(str(self.state)), []); common.add(str(self.state), "taken", piece="a", lease="L1")
        with open(self.state / "ledger.jsonl", "a") if self.state.exists() else open(os.devnull, "w") as f: f.write('{"at": 1, "event": "ta')
        common.add(str(self.state), "taken", piece="b", lease="L2"); got = common.ledger(str(self.state))
        self.assertEqual([(e.get("event"), e.get("piece")) for e in got], [("taken", "a"), ("taken", "b")]); self.assertTrue(all(abs(e["at"] - time.time()) < 60 for e in got))
    def test_one_at_a_time(self):
        self.state.mkdir(); first = common.hold(str(self.state))
        try: common.hold(str(self.state)); self.fail("two hold it")
        except words.Refused as refused: self.assertEqual(refused.faults, [("already_out", "plan")])
        first.close(); common.hold(str(self.state)).close()
    def test_hands_and_plan_are_read(self):
        self.hands += [self.hand("ended", "x", until=time.time() - 5), self.hand("later", "x", until=time.time() + 900)]; self.save()
        os.environ["AP_HANDS_FILE"] = str(self.root / "hands.json"); self.addCleanup(os.environ.pop, "AP_HANDS_FILE")
        self.assertEqual([h["name"] for h in common.load_hands()], ["one", "two", "later"]); self.assertEqual(common.load_plan(str(self.plan_file)), self.plan)
        self.plan_file.write_text("[1]"); (self.root / "hands.json").write_text('{"hands": [{"name": "x"}]}')
        for read, fault in ((lambda: common.load_plan(str(self.plan_file)), ("plan_form", "plan")), (common.load_hands, ("hands_form", "x"))):
            try: read(); self.fail(f"not refused: {fault}")
            except words.Refused as refused: self.assertEqual(refused.faults, [fault])


# name: (what is done to a good plan, the one code it is refused with). Each is a test: exactly this code, no other, and nothing written.
BAD = {
    "a_field_is_missing": (lambda w: w.plan.pop("outcome"), "plan_form"), "a_field_is_unknown": (lambda w: w.plan.update(owner="x"), "plan_form"),
    "a_piece_has_an_odd_name": (lambda w: w.plan["pieces"][0].update(id="../a"), "plan_form"), "no_minutes": (lambda w: w.plan.update(minutes=0), "plan_form"),
    "a_piece_has_no_test": (lambda w: w.plan["pieces"][0].update(test=[]), "piece_without_test"), "a_piece_has_no_green_line": (lambda w: w.plan["pieces"][0].update(green=[]), "piece_without_test"),
    "the_maker_could_change_the_test": (lambda w: w.plan.update(tests=["ci/other.py"]), "test_not_held test_not_held"),
    "no_sign_to_stop": (lambda w: w.plan.update(stop=[]), "no_stop"), "no_way_back": (lambda w: w.plan.update(back=""), "no_way_back"),
    "two_pieces_own_one_file": (lambda w: w.plan["pieces"][1]["files"].append("app/a/x.py"), "file_owned_twice"), "a_piece_owns_a_test": (lambda w: w.plan["pieces"][0]["files"].append("ci/t.py"), "owns_test"),
    "a_piece_owns_a_promise": (lambda w: w.plan["pieces"][0]["files"].append("app/promise.py"), "owns_promise"), "a_piece_owns_what_is_untouched": (lambda w: w.plan["pieces"][0]["files"].append("app/keep.py"), "owns_untouched"),
    "a_piece_owns_a_face": (lambda w: w.plan["pieces"][0]["files"].append("app/new.css"), "owns_face"), "a_face_lies_below": (lambda w: w.plan["pieces"][0]["files"].append("shop/**"), "owns_face"),
    "a_piece_owns_a_door": (lambda w: w.plan["pieces"][0]["files"].append("app/door.py"), "owns_door"),
    "after_nobody": (lambda w: w.plan["pieces"][0].update(after=["z"]), "after_unknown"), "after_in_a_circle": (lambda w: [p.update(after=[q]) for p, q in zip(w.plan["pieces"], "ba")], "after_unknown after_unknown"),
    "base_is_a_branch": (lambda w: w.plan.update(base="main"), "base_missing"), "nobody_knows_whose_data": (lambda w: w.git("remote", "remove", "origin"), "origin_missing"),
    "a_hand_may_never_get_it": (lambda w: w.git("remote", "set-url", "origin", "https://github.com/example/school"), "hand_never"),
    "a_hand_may_never_get_what_needs_nothing": (lambda w: (w.git("remote", "set-url", "origin", "https://github.com/example/school"), [p.update(needs=[]) for p in w.plan["pieces"]]), "hand_never"),
    "a_hand_may_never_get_what_needs_only_tests": (lambda w: (w.git("remote", "set-url", "origin", "https://github.com/example/school"), w.hands[1].update(never=[]), [p.update(needs=["tests"]) for p in w.plan["pieces"]]), "hand_never"),
    "the_sealed_lie_in_the_repository": (lambda w: (shutil.copytree(w.sealed, w.repo / "s"), w.plan["sealed"].update(dir=str(w.repo / "s"))), "sealed_in_repository"),
    "the_sealed_were_changed": (lambda w: w.put(w.sealed / "ci/s.py", "pass\n"), "sealed_changed"),
    "a_test_is_green_already": (lambda w: (w.put(w.repo / "app/a.py", "VALUE = 1\n"), w.git("commit", "-qam", "y"), w.plan.update(base=w.git("rev-parse", "HEAD")), w.plan["sealed"].update(w.lines(["ci/s.py", "b"], ["b"], ", sealed"))), "test_not_red"),
    "a_test_breaks_elsewhere": (lambda w: w.plan["pieces"][0].update(red=["not ok a is two"]), "red_elsewhere"), "the_sealed_break_elsewhere": (lambda w: w.plan["sealed"].update(red=["x"]), "red_elsewhere"),
    "no_machine_runs_the_tests": (lambda w: w.play(away=["one", "two"]), "test_not_run test_not_run test_not_run"),
}


class Check(World):
    def test_a_good_plan_is_ready(self):
        self.save(); r = self.run_plan("check"); self.assertEqual((r.returncode, r.out.strip()), (0, "ready " + self.digest()), r.err[-900:])
        self.assertEqual([e["digest"] for e in self.events("checked")], [self.digest()]); self.assertEqual([t["clean"] for t in self.log("test")], [True] * 3, "not a clean copy of base"); self.assertEqual(self.log("make"), [])
    def test_all_faults_of_the_form_at_once_and_no_test_runs(self):
        self.plan["pieces"][0]["files"] += ["ci/t.py", "app/b.py"]; self.plan["stop"] = []; self.save(); r = self.refuses("check", "owns_test", "file_owned_twice", "no_stop"); self.assertEqual(self.log("test"), [])
        for line in ("refused owns_test pieces.a.files: ", "refused no_stop stop: "): self.assertIn("\n" + line, "\n" + r.err)
    def test_a_school_repository_is_ready(self):
        self.git("remote", "set-url", "origin", "https://github.com/park-kyungchan/academy-tools"); self.hands[0]["never"] = self.hands[1]["never"] = []
        self.save(); r = self.run_plan("check"); self.assertEqual((r.returncode, r.out.strip()), (0, "ready " + self.digest()), r.err[-900:])
    def test_the_list_that_ships_closes_the_private_repositories_to_every_gemini_hand(self):
        hands = [h for h in json.loads((SCRIPTS.parent / "assets/hands.json").read_text())["hands"] if "gemini" in h["can"]]; self.assertTrue(hands)
        for h in hands: self.assertLessEqual({"park-kyungchan/academy-platform", "park-kyungchan/education-platform"}, set(h["never"]), h["name"])  # one repository, its name and its old one
    def test_opus_may_make_what_gemini_may_not_see(self):
        self.git("remote", "set-url", "origin", "https://github.com/example/school"); self.hands.append(self.hand("own", "here", can=["opus"], never=[]))
        for p in self.plan["pieces"]: p["needs"] = ["opus"]
        self.save(); self.assertEqual(self.run_plan("check").returncode, 0)
    def test_nobody_has_read_it(self):
        self.save(read=False); r = self.refuses("check", "not_read"); self.assertIn(self.digest(), r.err)
        for reader, verdict in (("opus", "not ripe"), ("gemini", "ripe")): (self.root / "reading.md").write_text(f"Reader: {reader}\nVerdict: {verdict}\nPlan: {self.digest()}\n"); self.refuses("check", "not_read")
    def test_it_was_changed_after_the_reading(self):
        self.save(); self.plan["minutes"] = 6; self.save(read=False); self.assertIn(self.digest(), self.refuses("check", "reading_stale").err); self.assertEqual(self.events("checked"), [])


def bad(spoil, codes):
    def test(self): spoil(self); self.save(); self.refuses("check", *codes.split()); self.assertEqual(self.events("checked"), [])
    return test
for name, (spoil, codes) in BAD.items(): setattr(Check, "test_refuses_when_" + name, bad(spoil, codes))


class Back(World):
    def lease(self, name, pieces="ab", hand="one", files=(), answer="All tests are green.\n", good="ab"):
        """An answered lease as plan out leaves it: the copy with the maker's change in it, not committed."""
        tree = self.state / name / "tree"; tree.mkdir(parents=True); shutil.copytree(self.repo / "app", tree / "app"); shutil.copytree(self.repo / "ci", tree / "ci"); shutil.copytree(self.repo / "shop", tree / "shop")
        for f in ("table.json", ".gitignore"): shutil.copy(self.repo / f, tree / f)
        self.put(tree / "app/keep.py", ""); os.chmod(tree / "app/keep.py", 0o755); self.git("init", "-q", cwd=tree); self.git("add", "-A", "-f", cwd=tree); self.git("commit", "-qm", "base", cwd=tree)
        for p in good: self.put(tree / f"app/{p}.py", "VALUE = 1\n")
        for path, text in dict(files).items(): self.put(tree / path, text)
        for f in tree.rglob("*.py"): os.utime(f, (OLD, OLD))
        (self.state / name / "answer.md").write_text(answer); (self.state / name / "exit").write_text("0")
        self.note("given", lease=name, hand=hand, pieces=list(pieces), stands_on=[], until=time.time() + 99); self.note("ended", lease=name, how="answered"); return tree
    def ready(self): self.save(); self.note("checked", digest=self.digest())
    def reds(self): return [(e["piece"], e["code"]) for e in self.events("red")]
    def test_a_good_whole_comes_back(self):
        self.ready(); self.lease("L1", files={"app/a/new.py": "x = 1\n"}); r = self.run_plan("back"); self.assertEqual(r.returncode, 0, r.err[-900:])
        self.assertEqual([e["piece"] for e in self.events("taken")], ["a", "b"]); self.assertEqual({(t["test"], t["clean"]) for t in self.log("test")}, {("two", True)}, "tested on the machine that made it, or not a clean copy")
        clone = self.root / "clone"; self.git("clone", "-q", str(self.repo), str(clone)); self.git("checkout", "-q", self.base, cwd=clone); self.git("apply", "--index", str(self.state / "back.patch"), cwd=clone)
        self.assertEqual(self.git("diff", "--cached", "--name-only", cwd=clone).split(), ["app/a.py", "app/a/new.py", "app/b.py"])
        got = json.loads((self.receipts / f"{self.digest()}.json").read_text()); self.assertEqual((got["digest"], got["repository"], got["base"]), (self.digest(), "example/toy", self.base))
        blob = lambda path: self.git("hash-object", str(clone / path)); self.assertEqual(got["files"], {p: blob(p) for p in ("app/a.py", "app/a/new.py", "app/b.py", "app/promise.py", "app/keep.py", "ci/t.py", "ci/front-end.json")})
        self.assertEqual(self.git("cat-file", "-t", got["files"]["app/a/new.py"]), "blob"); self.assertEqual(len(self.events("back")), 1)
    def spoiled(self, code, both=True, **lease):
        self.ready(); self.lease("L1", **lease); self.assertEqual(self.refuses("back", "not_all_back").codes, ["not_all_back"])
        self.assertEqual(self.reds(), [("a", code), ("b", code)] if both else [("a", code)]); self.assertEqual([e["piece"] for e in self.events("taken")], [] if both else ["b"]); self.assertFalse(self.receipts.exists())
    def test_a_maker_edits_a_test(self): self.spoiled("touched_test", files={"ci/t.py": "print('ok a is one'); print('ok b is one')\n"})
    def test_a_maker_edits_a_promise(self): self.spoiled("touched_test", files={"app/promise.py": "# VALUE is two\n"})
    def test_a_maker_touches_a_foreign_file(self): self.spoiled("foreign_file", files={"app/c.py": "VALUE = 1\n"})
    def test_a_new_file_that_git_does_not_show(self): self.spoiled("foreign_file", files={"app/hidden.tmp": "x"})
    def test_a_maker_makes_a_face(self): self.spoiled("touched_face", files={"app/a/x.css": "p {}"})
    def test_a_maker_reports_green_on_red(self): self.spoiled("test_red", both=False, good="b")
    def test_a_piece_is_judged_without_its_neighbour(self): self.spoiled("test_red", both=False, files={"app/a.py": "import runpy\nVALUE = runpy.run_path('app/b.py')['VALUE']\n"})
    def test_a_test_that_did_not_run(self): self.spoiled("test_silent", both=False, files={"app/a.py": "import os\nos._exit(0)\n"})
    def test_a_change_that_was_committed_is_seen(self):
        self.ready(); tree = self.lease("L1", files={"app/c.py": "VALUE = 1\n"}); self.git("add", ".", cwd=tree); self.git("commit", "-qm", "mine", cwd=tree); self.run_plan("back"); self.assertEqual(self.reds(), [("a", "foreign_file"), ("b", "foreign_file")])
    def test_a_link_is_foreign(self):
        self.ready(); tree = self.lease("L1"); (tree / "app/a").mkdir(); os.symlink("/etc/hostname", tree / "app/a/x"); self.run_plan("back"); self.assertEqual(self.reds(), [("a", "foreign_file"), ("b", "foreign_file")])
    def test_red_twice_is_opus(self):
        self.ready(); self.lease("L1", good="b"); self.lease("L2", "a", good=""); r = self.run_plan("back")
        self.assertEqual(self.reds(), [("a", "test_red")] * 2, r.err[-900:]); self.assertEqual([(e["piece"], e["code"]) for e in self.events("yours")], [("a", "red_twice")])
    def test_a_named_stop_is_opus(self):
        self.ready(); self.lease("L1", answer="So far.\nSTOP a: the promise is silent\n"); self.run_plan("back")
        self.assertEqual([(e["piece"], e["code"], e["detail"]) for e in self.events("yours")], [("a", "stop", "the promise is silent")]); self.assertEqual([e["piece"] for e in self.events("taken")], ["b"])
    def test_two_hands_finished_the_same_piece(self):
        self.ready(); self.lease("L1"); self.lease("L2", hand="two", files={"app/a/x.py": ""}); self.assertEqual(self.run_plan("back").returncode, 0); self.assertEqual([(e["piece"], e["lease"]) for e in self.events("taken")], [("a", "L1"), ("b", "L1")])
        self.assertNotIn("app/a/x.py", (self.state / "back.patch").read_text())
    def test_no_other_machine_is_there(self):
        self.play(away=["two"]); self.ready(); self.lease("L1"); r = self.run_plan("back"); self.assertEqual((r.returncode, self.events("red", "taken", "yours")), (75, []), r.err[-900:])
        self.play(); self.assertEqual(self.run_plan("back").returncode, 0); self.assertEqual(len(self.events("taken")), 2)
    def test_the_seam_is_red_in_the_sealed_tests(self):
        self.put(self.sealed / "ci/s.py", SEALED.replace("== \"1\"", "== \"1\" and not __import__('os').path.exists('app/b/x.py')")); self.plan["sealed"]["sha256"] = self.hash_sealed(); self.ready()
        self.lease("L1", files={"app/b/x.py": ""}); r = self.run_plan("back"); self.assertEqual((r.returncode, len(self.events("taken")), self.receipts.exists()), (1, 2, False), r.err[-900:]); self.assertIn("sealed", r.err)
    def test_the_seam_is_red_in_a_piece(self):
        self.plan["sealed"].update(self.lines(["ci/s.py", "b"], ["b"], ", sealed")); self.ready(); self.lease("L1", files={"app/a.py": "import os\nVALUE = 1 - os.path.exists('app/b/x.py')\n", "app/b/x.py": ""}); r = self.run_plan("back")
        self.assertEqual((r.returncode, len(self.events("taken")), self.receipts.exists()), (1, 2, False), r.err[-900:]); self.assertIn("not ok a is one", r.err)
    def test_the_plan_or_the_sealed_changed_meanwhile(self):
        self.ready(); self.lease("L1"); self.put(self.sealed / "ci/s.py", "pass\n"); self.refuses("back", "sealed_changed"); self.plan["minutes"] = 6; self.put(self.sealed / "ci/s.py", SEALED); self.save(); self.refuses("back", "not_checked")


class Out(World):
    def go(self, code=0): self.save(); self.note("checked", digest=self.digest()); return self.again(code)
    def again(self, code=0): r = self.run_plan("out"); self.assertEqual(r.returncode, code, r.err[-900:]); return r
    def taken(self): return sorted(e["piece"] for e in self.events("taken"))
    def made(self): return [(m["make"], m["pieces"]) for m in self.log("make")]
    def test_an_unchecked_plan_does_not_go_out(self): self.save(); self.note("checked", digest="0" * 64); self.refuses("out", "not_checked"); self.assertEqual(self.made(), [])
    def test_one_piece_is_one_small_run_with_a_whole_order(self):
        self.plan["pieces"][1]["after"] = ["a"]; self.hands = [self.hand("one", "iron", slack_seconds=50), self.hand("two", "cloud", at_once=0)]; self.go(); a, b = self.log("make")
        given = self.events("given")[0]; self.assertAlmostEqual(given["until"] - given["at"], 350, delta=5)
        self.assertEqual((a["pieces"], b["pieces"], self.taken()), (["a"], ["b"], ["a", "b"])); self.assertEqual((a["sees"]["a"], b["sees"]["a"]), ("VALUE = 0\n", "VALUE = 1\n"), "b does not stand on a")
        q = a["request"]; self.assertEqual((q["role"], q["host"], q["model"], q["timeout_seconds"], a["scratch"], a["noted"]), ("implementer", "one", "small", 300, False, True))
        self.assertEqual(a["order"].splitlines()[0], "FRONT END: none"); self.assertNotIn("sealed", a["order"]); self.assertNotIn("Red before", a["order"])
        for line in ("Outcome: a and b are one", "Piece: a", "Files: app/a.py, app/a/**", "Make: Let a be one.", "Test: python3 -B ci/t.py a", "Never touch: ci/**, app/promise.py, app/keep.py", "Stop: the promise is silent"): self.assertIn(line, a["order"].splitlines())
        self.assertEqual(self.git("rev-list", "--count", "HEAD", cwd=q["cwd"]), "1"); self.assertEqual({t["test"] for t in self.log("test")}, {"two"})
    def test_several_pieces_are_one_swarm(self):
        self.hands[1]["at_once"] = 0; self.go(); self.assertEqual(self.made(), [("one", ["a", "b"])]); m = self.log("make")[0]
        self.assertEqual((m["order"].splitlines()[0], m["request"]["model"]), ("/swarm FRONT END: none", "great")); self.assertIn("small", m["order"])
    def test_ten_pieces_on_two_machines_at_once(self):
        self.plan["pieces"] = [self.piece(p) for p in "abcdefghij"]; self.play(one=["together"], two=["together"]); self.go()
        self.assertEqual(sorted((n, len(p)) for n, p in self.made()), [("one", 5), ("two", 5)]); self.assertEqual(self.taken(), list("abcdefghij")); m = self.log("make"); self.assertLess(abs(m[0]["at"] - m[1]["at"]), 5)
    def test_a_hand_vanishes_and_the_piece_comes_back_once(self):
        self.plan["pieces"].pop(); self.plan["minutes"] = 0.02; self.play(one=["vanish"]); self.go(); self.assertEqual(self.made(), [("one", ["a"]), ("two", ["a"])]); self.assertEqual(self.taken(), ["a"]); self.assertEqual([e["how"] for e in self.events("ended")], ["vanished", "answered"])
    def test_two_hands_finish_the_same_piece(self):
        self.plan["pieces"] = [self.piece("a"), self.piece("b", after=["a"])]; self.plan["minutes"] = 0.02; self.play(one=["late"], two=["late", "late", "late", "late"]); self.hands[0]["slack_seconds"] = 0; self.hands[1]["slack_seconds"] = 60; self.go()
        self.assertEqual([(e["piece"], e["lease"]) for e in self.events("taken")][:1], [("a", "L1")], "the first that passes wins"); self.assertEqual((self.taken(), self.made()[:2]), (["a", "b"], [("one", ["a"]), ("two", ["a"])]))
    def test_a_hand_fails_and_the_next_gets_it(self):
        self.plan["pieces"].pop(); self.play(one=["fail"]); self.go(); self.assertEqual(self.made(), [("one", ["a"]), ("two", ["a"])]); self.assertEqual(self.taken(), ["a"])
    def test_a_piece_no_hand_can_keep_is_told(self):
        self.plan["pieces"].pop(); self.play(one=["fail"] * 9, two=["fail"] * 9); self.go(75); self.assertEqual(sorted(self.made()), [("one", ["a"])] * 2 + [("two", ["a"])] * 2)
    def test_a_hand_that_may_not_get_it_gets_nothing(self): self.hands[0]["never"] = ["example/toy"]; self.go(); self.assertEqual((self.made(), self.taken()), ([("two", ["a", "b"])], ["a", "b"]))
    def test_a_school_repository_goes_to_gemini(self):
        self.git("remote", "set-url", "origin", "https://github.com/park-kyungchan/academy-tools"); self.hands[0]["never"] = self.hands[1]["never"] = []
        self.save(); self.assertEqual(self.run_plan("check").returncode, 0)
        self.assertEqual(self.run_plan("out").returncode, 0); self.assertEqual(self.taken(), ["a", "b"])
        gemini = {h["name"] for h in self.hands if "gemini" in h["can"]}; self.assertTrue(self.made()); self.assertTrue(all(name in gemini for name, _ in self.made()))
    def test_a_school_repository_in_never_goes_nowhere(self):
        self.git("remote", "set-url", "origin", "https://github.com/park-kyungchan/academy-tools"); self.hands[0]["never"] = self.hands[1]["never"] = ["park-kyungchan/academy-tools"]
        self.save(); self.note("checked", digest=self.digest()); self.assertEqual(self.run_plan("out").returncode, 75); self.assertEqual(self.made(), [])
    def test_a_repository_without_origin_goes_to_no_gemini(self):
        self.git("remote", "remove", "origin"); self.hands[0]["never"] = self.hands[1]["never"] = []
        self.save(); self.note("checked", digest=self.digest()); self.assertEqual(self.run_plan("out").returncode, 75); self.assertEqual(self.made(), [])
    def test_no_machine_judges_and_the_work_waits(self):
        self.plan["pieces"].pop(); self.hands[1]["at_once"] = 0; self.play(away=["two"]); self.go(75); self.assertEqual((len(self.made()), self.events("red", "taken", "yours")), (1, []))
        self.play(); self.again(); self.assertEqual((len(self.made()), self.taken()), (1, ["a"]), "work that nobody could test went out again")
    def test_red_once_goes_out_again_with_its_reason(self):
        self.plan["pieces"].pop(); self.play(one=["lie"], two=["good"]); self.go(); self.assertEqual([e["code"] for e in self.events("red")], ["test_red"]); last = self.log("make")[-1]["order"]
        self.assertEqual((len(self.made()), self.taken()), (2, ["a"])); self.assertRegex(last, r"(?m)^Red before: test_red: "); self.assertIn("not ok a is one", last)
    def test_red_twice_and_a_stop_are_opus(self):
        self.plan["pieces"] = [self.piece("a"), self.piece("b", after=["a"])]; self.play(one=["lie"] * 3, two=["lie"] * 3); self.go(1); self.assertEqual((len(self.made()), self.taken()), (2, []))
        self.assertEqual([(e["piece"], e["code"]) for e in self.events("yours")], [("a", "red_twice")]); self.again(1); self.assertEqual(len(self.made()), 2, "what is Opus' went out again")
    def test_a_named_stop_goes_out_no_more(self): self.plan["pieces"].pop(); self.play(one=["stop"], two=["stop"]); self.go(1); self.assertEqual((len(self.made()), [e["code"] for e in self.events("yours")]), (1, ["stop"]))
    def test_a_shortage_is_a_line_and_not_a_wait(self):
        self.plan["pieces"].append(self.piece("c", needs=["gemini", "windows"])); r = self.go(75); self.assertIn("3 ready, 2 hands, missing: 1 with gemini+windows", r.out.splitlines()); self.assertEqual(self.taken(), ["a", "b"])
    def test_a_second_start_while_the_first_lives(self):
        self.play(one=["hold"], two=["hold"]); self.save(); self.note("checked", digest=self.digest()); first = self.start("out"); self.addCleanup(first.kill)
        self.wait(lambda: len(self.made()) == 2, "the hands were not called"); self.refuses("out", "already_out"); self.refuses("back", "already_out"); (self.root / "release").touch(); first.communicate(timeout=30); self.assertEqual((first.returncode, len(self.made()), self.taken()), (0, 2, ["a", "b"]))
    def test_killed_and_started_again_while_leases_stand(self):
        self.play(one=["hold"], two=["hold"]); self.save(); self.note("checked", digest=self.digest()); first = self.start("out"); self.addCleanup(first.kill)
        self.wait(lambda: len(self.made()) == 2, "the hands were not called"); os.killpg(first.pid, signal.SIGKILL); first.communicate(); second = self.start("out"); self.addCleanup(second.kill); time.sleep(1.5)
        self.assertIsNone(second.poll(), "it did not wait for the leases that stand"); self.assertEqual(len(self.made()), 2, "a leased piece went out twice"); (self.root / "release").touch(); second.communicate(timeout=30); self.assertEqual((second.returncode, len(self.made()), self.taken()), (0, 2, ["a", "b"]))
    def test_a_crash_after_any_step(self):
        self.plan["pieces"][1]["after"] = ["a"]; self.play(one=["lie"]); self.go(); f = self.state / "ledger.jsonl"; whole = f.read_text().splitlines(True); self.assertGreaterEqual(len(whole), 9); kept = self.root / "kept"; shutil.copytree(self.state, kept, symlinks=True)
        for k in range(1, len(whole)):
            for torn in ("", whole[k][:9]):
                shutil.rmtree(self.state); shutil.copytree(kept, self.state, symlinks=True); f.write_text("".join(whole[:k]) + torn); r = self.run_plan("out")
                got = sorted(json.loads(x)["piece"] for x in f.read_text().splitlines() if x.endswith("}") and '"event": "taken"' in x); self.assertEqual((r.returncode, got), (0, ["a", "b"]), (k, torn, r.err[-500:]))


if __name__ == "__main__":
    unittest.main(warnings="ignore")  # a warning printed into the middle of "name ... ok" would hide the line that plan looks for
