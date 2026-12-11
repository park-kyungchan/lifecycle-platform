"""Tests of evals/decision-cost/mine, the question catalog: synthetic session records, scratch directories, no model, no
network, no host file. Each fixture holds the marker MARK9911223 in a prompt, an answer, a command's argument, a unit key
and the digits of a path, and the output must hold none of it.
Run: python3 -I -B ci/test_decision_cost.py
"""
import importlib.machinery
import importlib.util
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
MINE = REPO / "evals" / "decision-cost" / "mine"
ANSWERS = REPO / "evals" / "decision-cost" / "answers.json"
SCHEMA = REPO / "ontology" / "work.schema.json"
PY = sys.executable
MARK = "MARK9911223"
STEPS = ("stops", "approvals", "merges", "owed uses", "delivery", "quota", "placement")
TREE = ["README.md", "check", "specs", "specs/ap", "specs/ap/measure.md", "crates", "crates/ap", "evals",
        "evals/decision-cost", "evals/decision-cost/mine", "ci", "bin", "bin/gh", "bin/rg", "bin/ls", "bin/cat", "bin/sed",
        "bin/head", "bin/echo", "bin/python3"]
STAGE = "/var/lib/agent-platform/units/unit-%s/wt/" % MARK
PLATFORM = "/root/workspace/platforms/lifecycle-platform/"
TASK = "/root/workspace/work/topic-%s" % MARK


def load_mine():
    loader = importlib.machinery.SourceFileLoader("decision_cost_mine", str(MINE))
    spec = importlib.util.spec_from_loader("decision_cost_mine", loader)
    mod = importlib.util.module_from_spec(spec)
    sys.dont_write_bytecode = True
    loader.exec_module(mod)
    return mod


def stamp(h, m, s, ms=0, day="2026-12-10"):
    return "%sT%02d:%02d:%02d.%03dZ" % (day, h, m, s, ms)


def tool(name, inp, tid):
    return {"type": "tool_use", "id": tid, "name": name, "input": inp}


def assistant(sid, mid, ts, blocks, usage, cwd):
    return {"type": "assistant", "sessionId": sid, "timestamp": ts, "cwd": cwd,
            "message": {"id": mid, "model": "fixture-model", "usage": usage, "content": blocks}}


def user(sid, ts, text, cwd):
    return {"type": "user", "sessionId": sid, "timestamp": ts, "cwd": cwd, "message": {"role": "user", "content": text}}


def usage(inp=0, read=0, write=0):
    return {"input_tokens": inp, "cache_read_input_tokens": read, "cache_creation_input_tokens": write, "output_tokens": 7}


def write_lines(path, lines):
    with open(path, "w", encoding="utf-8") as fh:
        for ln in lines:
            fh.write((ln if isinstance(ln, str) else json.dumps(ln)) + "\n")


def session_a():
    """A session with effects: three reads in one message (1000 tokens, 5 s), then reads before and after its first effect."""
    s, cwd = "sess-a", TASK
    m1 = usage(100, 700, 200)
    return [
        user(s, stamp(10, 0, 0), "prompt text %s" % MARK, cwd),
        assistant(s, "m1", stamp(10, 0, 3), [tool("Read", {"file_path": STAGE + "specs/ap/measure.md"}, "t1")], m1, cwd),
        assistant(s, "m1", stamp(10, 0, 4), [tool("Bash", {"command": "ap status unit-%s" % MARK}, "t2")], m1, cwd),
        assistant(s, "m1", stamp(10, 0, 5), [{"type": "text", "text": "answer %s" % MARK},
                                             tool("Bash", {"command": "cd /x && ont fn sql_work_brief < /dev/null"}, "t3")], m1, cwd),
        user(s, stamp(10, 0, 6), "tool result %s" % MARK, cwd),
        assistant(s, "m2", stamp(10, 0, 8), [tool("Bash", {"command": "rg -n %s specs/ap/x.md" % MARK}, "t4")], usage(50), cwd),
        assistant(s, "m3", stamp(10, 0, 20), [tool("Edit", {"file_path": PLATFORM + "evals/x.py", "old_string": MARK}, "t5")],
                  usage(999), cwd),
        user(s, stamp(10, 0, 28), "tool result", cwd),
        assistant(s, "m4", stamp(10, 0, 30), [tool("Bash", {"command": "ap status"}, "t6")], usage(90), cwd),
        assistant(s, "m5", stamp(10, 0, 40), [tool("Bash", {"command": "git add -A && git commit -m 'x %s'" % MARK}, "t7")],
                  usage(999), cwd),
        assistant(s, "m6", stamp(10, 0, 50), [tool("TodoWrite", {"todos": []}, "t8"), tool("REPL", {"code": MARK}, "t9")],
                  usage(999), cwd),
        assistant(s, "m7", stamp(10, 1, 0), [tool("Read", {"file_path": PLATFORM + "specs/ap/measure.md"}, "t10")], usage(80), cwd),
        assistant(s, "m8", stamp(10, 1, 10), [tool("Bash", {"command": "git status"}, "t11")], usage(5), cwd),
    ]


def session_b(prefix="", day="2026-12-10", sid="sess-b"):
    """A session with no effect."""
    cwd, p = "/root/workspace/work/topic-two", prefix
    return [
        user(sid, stamp(11, 0, 0, day=day), "prompt", cwd),
        assistant(sid, p + "b1", stamp(11, 0, 0, 500, day), [tool("Bash", {"command": "ap status"}, p + "u1")], usage(10), cwd),
        assistant(sid, p + "b2", stamp(11, 0, 5, day=day), [tool("Read", {"file_path": STAGE + "specs/ap/measure.md"}, p + "u2")],
                  usage(40), cwd),
        assistant(sid, p + "b3", stamp(11, 0, 6, day=day), [tool("WebFetch", {"url": "https://example.invalid/" + MARK}, p + "u3")],
                  usage(), cwd),
        assistant(sid, p + "b4", stamp(11, 0, 7, day=day), [tool("mcp__ont__ont_fn", {"name": "sql_check_host", "parameters": {}}, p + "u4"),
                                                            tool("mcp__ont__ont_search", {"object_type": "unit"}, p + "u5")],
                  usage(60), cwd),
    ]


def session_c():
    """Privacy fixtures: paths and commands that hold the marker."""
    s, cwd = "sess-c", "/root/workspace/work/topic-three"
    paths = ["/root/workspace/platforms/academy-platform/content/lesson-9911223.md",
             "/root/workspace/work/task-%s/wt/academy-platform/x/%s" % (MARK, MARK),
             STAGE + "content/lesson-%s.md" % MARK,
             STAGE + "crates/%s/lib.rs" % MARK,
             "/tmp/%s.txt" % MARK,
             "/home/someone/%s/notes-9911223.md" % MARK]
    blocks = [tool("Read", {"file_path": p}, "p%d" % i) for i, p in enumerate(paths)]
    blocks += [tool("Grep", {"pattern": MARK, "path": STAGE + "crates/dir-%s" % MARK}, "g1"),
               tool("Bash", {"command": "rg %s /root/workspace/platforms/academy-platform" % MARK}, "g2"),
               tool("Bash", {"command": "./%s/run 9911223" % MARK}, "g3"),
               tool("Bash", {"command": "ont fn %s-9911223" % MARK}, "g4"),
               tool("Bash", {"command": "case $x in\n  zqblackbox)\n    ls ;;\nesac"}, "g5"),
               tool("Bash", {"command": "arr=(\n  git zqblackbox\n  zqblackbox\n)"}, "g6"),
               tool("Bash", {"command": "printf '{\"view\":\"zqblackbox\"}' | ont render"}, "g7"),
               tool("Bash", {"command": "printf '{\"object_type\":\"zqblackbox\"}' | ont search"}, "g8"),
               tool("Bash", {"command": "ap zqblackbox && git zqblackbox"}, "g9"),
               tool("mcp__ont__ont_fn", {"name": "zqblackbox"}, "g10"),
               tool("mcp__ont__ont_search", {"object_type": "zqblackbox"}, "g11")]
    return [user(s, stamp(12, 0, 0), "prompt %s" % MARK, cwd),
            assistant(s, "c1", stamp(12, 0, 5), blocks, usage(900), cwd),
            "this line is no json %s" % MARK,
            {"type": "assistant", "message": {"usage": {}}}]


class Fixture(unittest.TestCase):
    def setUp(self):
        self.tmp = Path(tempfile.mkdtemp())
        self.addCleanup(shutil.rmtree, self.tmp, True)
        self.records = self.tmp / "records"
        self.records.mkdir()
        self.tree = self.tmp / "tree.txt"
        self.tree.write_text("\n".join(TREE) + "\n")

    def put(self, name, lines):
        write_lines(self.records / name, lines)

    def run_mine(self, *args, tree=True, cwd=None, mine=MINE):
        cmd = [PY, "-I", "-B", str(mine)] + list(args)
        if tree and "--tree" not in args:
            cmd += ["--tree", str(self.tree)]
        return subprocess.run(cmd, capture_output=True, text=True, cwd=str(cwd or self.tmp), stdin=subprocess.DEVNULL)

    def catalog(self, *args):
        res = self.run_mine("--records", str(self.records), *args)
        self.assertEqual(res.returncode, 0, res.stderr)
        return json.loads(res.stdout)


def row(out, target, kind, member="questions"):
    rows = [r for r in out[member] if r["target"] == target and (member == "instructions" or r["kind"] == kind)]
    assert len(rows) == 1, (target, kind, [(r["target"], r.get("kind")) for r in out[member]])
    return rows[0]


class TestProgram(Fixture):
    def test_the_arguments_are_checked(self):
        r = str(self.records)
        for args in ([], ["--records"], ["--records", str(self.tmp / "missing")], ["--records", r, "--since", "2026-13-01"],
                     ["--records", r, "--since", "yesterday"], ["--records", r, "--top", "x"], ["--records", r, "--top", "-1"],
                     ["--records", r, "--bogus"], ["--records", r, "--map", str(self.tmp / "none.json")],
                     ["--records", r, "--out", str(self.tmp / "no" / "dir" / "out.json")]):
            self.assertEqual(self.run_mine(*args).returncode, 2, args)
        bad = self.tmp / "bad.json"
        for text in ("{", "[]", '{"targets":{}}', '{"targets":[{"pattern":"a","area":"nowhere"}]}',
                     '{"rhythm":[{"question":"q","step":"s"}]}'):
            bad.write_text(text)
            self.assertEqual(self.run_mine("--records", r, "--map", str(bad)).returncode, 2, text)

    def test_counts_weights_and_the_first_effect(self):
        self.put("a.jsonl", session_a())
        self.put("b.jsonl", session_b())
        out = self.catalog()
        self.assertEqual(out["sessions"], 2)
        self.assertEqual(out["totals"], {"reads": 12, "effects": 2, "skipped": 0})
        status = row(out, "ap status", "store")
        self.assertEqual(status["calls"], 3)
        self.assertEqual((status["calls_before_effect"], status["calls_after_effect"]), (2, 1))
        self.assertEqual(status["sessions"], 2)
        # 1000/3 + 90 + 10 tokens and 5000/3 + 2000 + 500 ms; before the effect 1000/3 + 10 and 5000/3 + 500
        self.assertEqual((status["context_tokens"], status["seconds"]), (433, 4))
        self.assertEqual((status["context_tokens_before_effect"], status["seconds_before_effect"]), (343, 2))
        self.assertEqual(status["answer"], "ap status")
        self.assertEqual(status["area"], "sessions_requests")
        fn = row(out, "ont fn sql_work_brief", "store")
        self.assertEqual((fn["calls"], fn["context_tokens"], fn["seconds"], fn["answer"]), (1, 333, 1, "ont fn sql_work_brief"))
        self.assertEqual(row(out, "ont fn sql_check_host", "store")["context_tokens"], 30)
        self.assertEqual(row(out, "ont search unit", "store")["answer"], NO_ANSWER)
        self.assertEqual(row(out, "git status", "git_state")["calls_after_effect"], 1)
        self.assertEqual(row(out, "WebFetch", "other")["calls"], 1)
        for r in out["questions"]:
            self.assertEqual(r["calls"], r["calls_before_effect"] + r["calls_after_effect"])
            self.assertLessEqual(r["context_tokens_before_effect"], r["context_tokens"])
        # the instruction reads are their own list, never a question row
        self.assertFalse([r for r in out["questions"] if r["kind"] == "instructions"])
        spec = row(out, "<wt>/specs/ap/measure.md", None, "instructions")
        self.assertEqual((spec["calls"], spec["sessions"], spec["context_tokens"]), (3, 2, 333 + 40 + 80))
        self.assertEqual(row(out, "rg", None, "instructions")["context_tokens"], 50)
        # the order: tokens descending, then target, then kind
        keys = [(-r["context_tokens"], r["target"], r["kind"]) for r in out["questions"]]
        self.assertEqual(keys, sorted(keys))

    def test_a_message_counts_once_in_its_earliest_session(self):
        self.put("a.jsonl", session_a())
        self.put("b.jsonl", session_b())
        base = self.catalog()
        fork = [dict(ln, sessionId="sess-fork", timestamp=stamp(13, 0, i)) for i, ln in enumerate(session_a()[:6])]
        self.put("fork.jsonl", fork)
        again = self.catalog()
        self.assertEqual(again["totals"], base["totals"])
        self.assertEqual(again["questions"], base["questions"])
        self.assertEqual(again["sessions"], base["sessions"])

    def test_since_compares_each_lines_own_timestamp(self):
        old = session_b("old-", "2026-12-09", "sess-old")
        self.put("old.jsonl", old)
        self.put("b.jsonl", session_b())
        self.assertEqual(self.catalog()["totals"]["reads"], 10)
        out = self.catalog("--since", "2026-12-10")
        self.assertEqual((out["since"], out["totals"]["reads"], out["sessions"]), ("2026-12-10", 5, 1))
        self.assertIsNone(self.catalog()["since"])

    def test_effects_neither_calls_and_the_writing_verbs(self):
        s, cwd = "sess-c2", "/root/workspace/work/topic-four"
        cmds = [("Bash", {"command": "ap unit approve k --head abc --reason r"}), ("Bash", {"command": "ap request < r.json"}),
                ("Bash", {"command": "ap deliver < r.json"}), ("Bash", {"command": "ont --sql-store /x action apply < a.json"}),
                ("Bash", {"command": "ont action batch"}), ("Bash", {"command": "git -C /x push origin HEAD"}),
                ("mcp__ont__ont_action_apply", {"action_type": "x"}), ("Write", {"file_path": "/root/x.txt", "content": "c"}),
                ("NotebookEdit", {"notebook_path": "/root/n.ipynb"}), ("MultiEdit", {"file_path": "rel/x.py"}),
                ("Bash", {"command": "ap measure sessions"}), ("Bash", {"command": "ap unit run k"})]
        reads = [("Bash", {"command": "ap deliver plan < r.json"}), ("Bash", {"command": "ap deliver check"}),
                 ("Bash", {"command": "ap unit page k"}), ("Bash", {"command": "ont action list"}),
                 ("Bash", {"command": "echo hi > out.txt"}), ("Bash", {"command": "sed -i s/a/b/ f"}),
                 ("mcp__ont__ont_action_list", {}), ("Edit", {"file_path": "/tmp/scratch.txt"}),
                 ("Bash", {"command": "ap check /x -- ./check"})]
        neither = [(n, {}) for n in ("REPL", "Poll", "TaskCreate", "TaskUpdate", "TaskList", "TaskGet", "TaskStop", "TodoWrite")]
        lines = [assistant(s, "e%d" % i, stamp(9, 0, i + 1), [tool(n, inp, "x%d" % i)], usage(10), cwd)
                 for i, (n, inp) in enumerate(cmds + reads + neither)]
        self.put("c.jsonl", lines)
        out = self.catalog()
        self.assertEqual(out["totals"], {"reads": len(reads), "effects": len(cmds), "skipped": 0})
        self.assertEqual(row(out, "/tmp/#", "other")["calls"], 1)
        self.assertEqual(row(out, "ap deliver plan", "store")["calls"], 1)
        self.assertEqual(row(out, "ap check", "store")["calls"], 1)

    def test_the_output_holds_no_marker_and_no_digit_of_a_path(self):
        self.put("a.jsonl", session_a())
        self.put("c.jsonl", session_c())
        res = self.run_mine("--records", str(self.records))
        self.assertEqual(res.returncode, 0, res.stderr)
        for text in (MARK, "9911223", "unit-MARK", "topic-", "task-", "lesson", "zqblackbox"):
            self.assertNotIn(text, res.stdout, text)
        out = json.loads(res.stdout)
        self.assertEqual(out["totals"]["skipped"], 2)
        targets = {(r["target"], r["kind"]) for r in out["questions"]} | {(r["target"], "instructions") for r in out["instructions"]}
        for want in (("<academy>/#", "instructions"), ("<academy>/#", "other"), ("<wt>/#", "instructions"), ("<wt>/#", "code"),
                     ("/tmp/#", "other"), ("/home/someone/#", "other"), ("rg", "search"), ("#", "other"), ("ont fn #", "store"), ("ont render #", "store"), ("ont search #", "store"), ("git #", "other"),
                     ("ap #", "other")):
            self.assertIn(want, targets)
        # the stage's path of this repository's tree is kept, the Academy ones under content/ and crates/ are not
        self.assertIn(("<wt>/specs/ap/measure.md", "instructions"), targets)

    def test_the_tree_comes_from_git_without_the_option_and_fails_closed(self):
        record = [assistant("s", "m", stamp(8, 0, 1), [tool("Read", {"file_path": STAGE + "specs/ap/measure.md"}, "r1"),
                                                         tool("Read", {"file_path": STAGE + "specs/ap/missing.md"}, "r2")],
                            usage(10), TASK)]
        self.put("r.jsonl", record)
        scratch = self.tmp / "scratch"
        (scratch / "evals" / "decision-cost").mkdir(parents=True)
        (scratch / "specs" / "ap").mkdir(parents=True)
        shutil.copy(MINE, scratch / "evals" / "decision-cost" / "mine")
        shutil.copy(REPO / "evals" / "readout.py", scratch / "evals" / "readout.py")
        shutil.copy(ANSWERS, scratch / "evals" / "decision-cost" / "answers.json")
        (scratch / "specs" / "ap" / "measure.md").write_text("x\n")
        git = ["git", "-c", "user.name=t", "-c", "user.email=t@example.invalid", "-c", "commit.gpgsign=false"]
        env = {k: v for k, v in os.environ.items() if not k.startswith("GIT_")}
        for cmd in (git + ["init", "-q"], git + ["add", "-A"], git + ["commit", "-q", "-m", "x"]):
            subprocess.run(cmd, cwd=str(scratch), env=env, check=True, capture_output=True)
        out = self.run_mine("--records", str(self.records), tree=False, mine=scratch / "evals" / "decision-cost" / "mine")
        self.assertEqual(out.returncode, 0, out.stderr)
        targets = {r["target"] for r in json.loads(out.stdout)["instructions"]}
        self.assertEqual(targets, {"<wt>/specs/ap/measure.md", "<wt>/#"})
        # not a checkout: every stage path is `<wt>/#`
        plain = self.tmp / "plain"
        (plain / "evals" / "decision-cost").mkdir(parents=True)
        shutil.copy(MINE, plain / "evals" / "decision-cost" / "mine")
        shutil.copy(REPO / "evals" / "readout.py", plain / "evals" / "readout.py")
        out = self.run_mine("--records", str(self.records), "--map", str(ANSWERS), tree=False,
                            mine=plain / "evals" / "decision-cost" / "mine")
        self.assertEqual(out.returncode, 0, out.stderr)
        self.assertEqual({r["target"] for r in json.loads(out.stdout)["instructions"]}, {"<wt>/#"})

    def test_the_same_input_gives_the_same_bytes_and_only_the_outputs_are_written(self):
        self.put("a.jsonl", session_a())
        self.put("b.jsonl", session_b())
        self.put("c.jsonl", session_c())
        before = sorted(str(p.relative_to(self.tmp)) for p in self.tmp.rglob("*"))
        first = self.run_mine("--records", str(self.records))
        second = self.run_mine("--records", str(self.records))
        self.assertEqual(first.stdout, second.stdout)
        self.assertEqual(sorted(str(p.relative_to(self.tmp)) for p in self.tmp.rglob("*")), before)
        dest, cases = self.tmp / "out.json", self.tmp / "cases.json"
        res = self.run_mine("--records", str(self.records), "--out", str(dest), "--cases", str(cases))
        self.assertEqual((res.returncode, res.stdout), (0, ""))
        self.assertEqual(dest.read_text(), first.stdout)
        self.assertEqual(json.loads(cases.read_text()), [])
        self.assertEqual(sorted(str(p.relative_to(self.tmp)) for p in self.tmp.rglob("*")),
                         sorted(before + ["out.json", "cases.json"]))
        self.assertFalse(list((REPO / "evals" / "decision-cost").glob("__pycache__")))
        obj = json.loads(first.stdout)
        self.assertEqual(first.stdout, json.dumps(obj, sort_keys=True, separators=(",", ":")) + "\n")

    def test_top_cuts_only_the_questions(self):
        self.put("a.jsonl", session_a())
        self.put("b.jsonl", session_b())
        full, cut = self.catalog(), self.catalog("--top", "2")
        self.assertEqual(cut["questions"], full["questions"][:2])
        self.assertGreater(len(full["questions"]), 2)
        for member in ("rhythm", "instructions", "areas", "totals"):
            self.assertEqual(cut[member], full[member])
        self.assertEqual(len(self.catalog("--top", "0")["questions"]), 0)
        self.assertEqual(self.catalog()["questions"], full["questions"])

    def test_the_map_answers_first_match_and_areas_and_rhythm(self):
        self.put("a.jsonl", session_a())
        self.put("b.jsonl", session_b())
        mapping = {"targets": [{"pattern": "ap status", "call": "first", "area": "sessions_requests"},
                               {"pattern": "ap *", "call": "second", "area": "storage_backups"},
                               {"pattern": "git *", "call": "", "area": "hosts_placement"},
                               {"pattern": "Ont fn *", "call": "case sensitive", "area": "other"}],
                   "rhythm": [{"question": "q one", "step": "s1", "area": "accounts_quota_credit", "call": "c", "patterns": []}]}
        path = self.tmp / "map.json"
        mapping["rhythm"] += [{"question": "q two", "step": "s2", "area": "releases_installs", "call": None,
                               "patterns": ["ont fn *", "ap status", "nothing"]},
                              {"question": "q three", "step": "s3", "area": "other", "call": "ont fn sql_check_host",
                               "patterns": ["ont fn sql_check_host"]}]
        path.write_text(json.dumps(mapping))
        out = self.catalog("--map", str(path))
        status = row(out, "ap status", "store")
        self.assertEqual((status["answer"], status["area"]), ("first", "sessions_requests"))
        self.assertEqual(row(out, "ap status", "store")["answer"], "first")
        git = row(out, "git status", "git_state")
        self.assertEqual((git["answer"], git["area"]), (NO_ANSWER, "hosts_placement"))
        self.assertEqual(row(out, "ont fn sql_work_brief", "store")["area"], "other")
        self.assertEqual(row(out, "ont fn sql_work_brief", "store")["answer"], NO_ANSWER)
        # q two: ont fn sql_work_brief 333.3, ont fn sql_check_host 30, ap status 333.3 + 90 + 10
        self.assertEqual([(r["step"], r["calls"], r["context_tokens"], r["answer"]) for r in out["rhythm"]],
                         [("s1", 0, 0, "c"), ("s2", 5, 796, NO_ANSWER), ("s3", 1, 30, "ont fn sql_check_host")])
        # every row is in areas, the rhythm rows included, and answered counts those with a store answer
        total = sum(a["rows"] for a in out["areas"].values())
        self.assertEqual(total, len(self.catalog("--map", str(path), "--top", "1000")["questions"]) + 3)
        self.assertEqual(sorted(out["areas"]), sorted(["hosts_placement", "accounts_quota_credit", "storage_backups",
                                                       "releases_installs", "sessions_requests", "other"]))
        self.assertEqual(out["areas"]["accounts_quota_credit"], {"rows": 1, "answered": 1})
        self.assertEqual(out["areas"]["releases_installs"], {"rows": 1, "answered": 0})
        self.assertEqual(out["areas"]["storage_backups"]["answered"], 0)

    def test_cases_are_copied_from_answered_matched_entries(self):
        self.put("a.jsonl", session_a())
        case_a = {"id": "q11", "case": "N1", "question": "What is next?", "args": {}, "fn": None, "expect": None, "gap": "none"}
        case_b = {"id": "q12", "case": "N2", "question": "Not asked", "args": {}, "fn": None, "expect": None, "gap": "none"}
        case_c = {"id": "q13", "case": "N3", "question": "No answer", "args": {}, "fn": None, "expect": None, "gap": "none"}
        case_d = {"id": "q14", "case": "N4", "question": "Rhythm", "args": {"unit": "u"}, "fn": None, "expect": None, "gap": "x"}
        mapping = {"targets": [{"pattern": "ap status", "call": "ap status", "area": "other", "case": case_a},
                               {"pattern": "ont fn nothing_asked", "call": "x", "area": "other", "case": case_b},
                               {"pattern": "git status", "call": "", "area": "other", "case": case_c},
                               {"pattern": "ap deliver plan", "call": "ap deliver plan", "area": "other"}],
                   "rhythm": [{"question": "r", "step": "s", "area": "other", "call": "ap status", "patterns": [], "case": case_d}]}
        path, dest = self.tmp / "map.json", self.tmp / "cases.json"
        path.write_text(json.dumps(mapping))
        self.catalog("--map", str(path), "--cases", str(dest))
        self.assertEqual(dest.read_text(), "[\n" + ",\n".join(json.dumps(c) for c in (case_a, case_d)) + "\n]\n")

    def test_rows_with_no_session_are_present_in_the_rhythm(self):
        self.put("empty.jsonl", [user("s", stamp(1, 0, 0), "hello", TASK)])
        out = self.catalog()
        self.assertEqual((out["questions"], out["instructions"], out["totals"]), ([], [], {"reads": 0, "effects": 0, "skipped": 0}))
        self.assertEqual({r["step"] for r in out["rhythm"]} >= set(STEPS), True)
        self.assertTrue(all(r["calls"] == 0 and r["context_tokens"] == 0 for r in out["rhythm"]))

    def test_the_default_map_is_valid_and_answers_with_names_of_the_schema(self):
        mapping = json.loads(ANSWERS.read_text())
        schema = json.loads(SCHEMA.read_text())
        self.assertTrue({e["step"] for e in mapping["rhythm"]} >= set(STEPS))
        for e in mapping["targets"] + mapping["rhythm"]:
            self.assertIn(e["area"], load_mine().AREAS)
            for word in e["call"].split(" fn ")[1:]:
                self.assertIn(word.split()[0], schema["functions"])
        for e in mapping["targets"]:
            if e["pattern"].startswith("ont render "):
                self.assertIn(e["pattern"].split()[2], schema["views"])
            if e["pattern"].startswith("ont fn "):
                self.assertIn(e["pattern"].split()[2], schema["functions"])
        # a record that asked nothing still gives each step of the rhythm, answered
        self.put("empty.jsonl", [user("s", stamp(1, 0, 0), "hello", TASK)])
        out = self.catalog()
        self.assertEqual(len(out["rhythm"]), len(mapping["rhythm"]))
        self.assertTrue(all(r["answer"] != NO_ANSWER for r in out["rhythm"]))


NO_ANSWER = "no store answer"


class TestForms(unittest.TestCase):
    """The functions of the program, as tables."""

    @classmethod
    def setUpClass(cls):
        cls.m = load_mine()
        cls.ctx = cls.m.Context(set(TREE), cls.m.repository_schema())

    def test_hashes(self):
        h = self.m.hashes
        self.assertEqual(h("a/123e4567-e89b-12d3-a456-426614174000/b"), "a/#/b")
        self.assertEqual(h("x-deadbeef1234.md"), "x-#.md")
        self.assertEqual(h("abcdefabcdef"), "abcdefabcdef")
        self.assertEqual(h("file12.md"), "file#.md")
        self.assertEqual(h("decade-12"), "decade-#")

    def test_normalized_paths(self):
        n = lambda p, cwd=None: self.m.norm_path(p, cwd, set(TREE))  # noqa: E731
        table = {
            "/var/lib/agent-platform/units/k/wt/specs/ap/measure.md": "<wt>/specs/ap/measure.md",
            "/var/lib/agent-platform/units/k/wt/specs/ap": "<wt>/specs/ap",
            "/var/lib/agent-platform/units/k/wt/specs/ap/": "<wt>/specs/ap",
            "/var/lib/agent-platform/units/k/wt/specs/ap/measure.mdx": "<wt>/#",
            "/var/lib/agent-platform/units/k/wt/spec": "<wt>/#",
            "/var/lib/agent-platform/units/k/wt/crates/%s/lib.rs" % MARK: "<wt>/#",
            "/var/lib/agent-platform/units/k/wt": "<wt>/",
            "/var/lib/agent-platform/reviews/work/k1/specs/ap/measure.md": "<review>/specs/ap/measure.md",
            "/var/lib/agent-platform/reviews/work/k1/other.md": "<review>/#",
            "/var/lib/agent-platform/units/k/x.run.json": "<unit>/#",
            "/root/workspace/work/s1/wt/lifecycle-platform/ci/test_a1.py": "<wt>/ci/test_a#.py",
            "/root/workspace/work/s1/wt/lifecycle-corpus/a.md": "lifecycle-corpus/#",
            "/root/workspace/work/s1/wt/academy-platform/a.md": "<academy>/#",
            "/root/workspace/work/s1/notes/a.md": "<work>/#",
            "/root/workspace/work/s1/wt": "<work>/#",
            "/root/workspace/work/s1/wt/lifecycle-platform/../../x": "<work>/#",
            "/root/workspace/platforms/lifecycle-platform/specs/ap/measure.md": "<wt>/specs/ap/measure.md",
            "/root/workspace/platforms/academy-platform/README.md": "<academy>/#",
            "/root/workspace/platforms/academy-platform": "<academy>/#",
            "/root/workspace/platforms/lifecycle-corpus/x": "lifecycle-corpus/#",
            "/tmp/a/b": "/tmp/#", "/tmp": "/tmp/#",
            "/etc/agent-platform/policy.json": "/etc/agent-platform/policy.json",
            "/usr/local/bin/ap": "/usr/local/bin/ap",
            "/root/workspace/external/reference-docs/palantir/doc12.md": "/root/workspace/external/reference-docs/palantir/doc#.md",
            "/srv/98765432/file": "/srv/#/#", "/home/zq12345mark/x/y": "/home/zq#mark/#",
            "/home/user/x/y": "/home/user/#", "/root/.claude/projects/z": "/root/.claude/#", "/x": "/x/#",
            "~/x/y": "/root/x/#",
        }
        for path, want in table.items():
            self.assertEqual(n(path), want, path)
        self.assertEqual(n("specs/ap/measure.md", "/var/lib/agent-platform/units/k/wt"), "<wt>/specs/ap/measure.md")
        self.assertEqual(n("specs/x", "/var/lib/agent-platform/units/k/wt"), "<wt>/#")
        self.assertEqual(n("specs/x"), "#")
        self.assertEqual(n(""), "#")
        self.assertEqual(self.m.norm_path("/var/lib/agent-platform/units/k/wt/specs", None, set()), "<wt>/#")

    def d(self, tool, inp, cwd=None):
        return self.m.describe(tool, inp, cwd, self.ctx)

    def test_shell_forms(self):
        d = lambda cmd, cwd=None: self.d("Bash", {"command": cmd}, cwd)  # noqa: E731
        table = {
            "ap status KEY-12 --requests": ("read", "store", "ap status"),
            "cd /x && ap orchestrate status": ("read", "store", "ap orchestrate #"),
            "set -o pipefail; ap status --sql-brief": ("read", "store", "ap status"),
            "ap deliver plan < r.json": ("read", "store", "ap deliver plan"),
            "ap deliver check": ("read", "store", "ap deliver check"),
            "ap unit page k": ("read", "other", "ap unit #"),
            "ap check /x --timeout 9 -- ./check": ("read", "store", "ap check"),
            "ap fn horizon < r.json": ("read", "store", "ap fn horizon"),
            "ap fn Bad-Name": ("read", "store", "ap fn #"),
            "ap merge request": ("read", "other", "ap #"),
            "ap deliver": ("effect", None, None), "ap deliver accepts": ("effect", None, None),
            "ap unit approve k --head a": ("effect", None, None), "ap unit ready k": ("effect", None, None),
            "ap request < x": ("effect", None, None), "ap intent < x": ("effect", None, None),
            "ap measure sessions": ("effect", None, None),
            "ont --sql-store /x fn sql_work_brief": ("read", "store", "ont fn sql_work_brief"),
            "ont fn %s" % MARK: ("read", "store", "ont fn #"),
            "echo '{\"object_type\":\"unit\"}' | ont search": ("read", "store", "ont search unit"),
            "echo \"{\\\"object_type\\\":\\\"host\\\"}\" | ont get": ("read", "store", "ont get host"),
            "echo '{\"object_type\":\"Bad %s\"}' | ont search" % MARK: ("read", "store", "ont search #"),
            "ont render --section units_live --write f --preimage-dir d": ("read", "store", "ont render units_live"),
            "echo '{\"view\":\"credit_pools\"}' | ont render": ("read", "store", "ont render credit_pools"),
            "ont action list": ("read", "store", "ont action list"),
            "ont schema plan f": ("read", "store", "ont schema plan"),
            "ont action apply < a.json": ("effect", None, None), "ont --store s action batch": ("effect", None, None),
            "git -C /x diff HEAD": ("read", "git_state", "git diff"),
            "git commit -m x": ("effect", None, None), "git add . && git push": ("effect", None, None),
            "git ls-tree -r HEAD": ("read", "git_state", "git ls-tree"),
            "git checkout x": ("read", "other", "git #"),
            "gh pr view 5": ("read", "git_state", "gh pr"), "gh api repos/x": ("read", "git_state", "gh api"),
            "python3 -I -B x.py %s" % MARK: ("read", "other", "python3"),
            "./check content": ("read", "other", "check"),
            "./%s/run 99" % MARK: ("read", "other", "#"),
            "ls": ("read", "search", "ls"),
            "echo hi > out.txt": ("read", "other", "echo"),
            "sed -i s/a/b/ f": ("read", "other", "sed"),
            "": ("read", "other", "#"),
            "for f in a; do ap status; done": ("read", "store", "ap status"),
            # no word of a multi-line argument, of a here-document body or of a comment is the form of the call
            'echo "header\nzqmarkone tail"': ("read", "other", "echo"),
            'BODY="first line\nzqmarktwo words"\ngh pr view 1': ("read", "git_state", "gh pr"),
            "cat <<'EOF' > f\nzqmarkthree words\nEOF\nap status": ("read", "store", "ap status"),
            "# zqmarkfour comment\nap status": ("read", "store", "ap status"),
            'echo "abc\nzqmarkfive': ("read", "other", "#"),
            "git commit -m \"a\nap status\"": ("effect", None, None),
            # a here-document opened in an earlier part of its line, a comment that holds `;` or `|`, an option value
            "cat > F <<'EOF' && echo written\nzqsecretone is the topic\nEOF\nap status": ("read", "store", "ap status"),
            "cat <<'EOF' | cat > F\nzqsecrettwo is the topic\nEOF\nap status": ("read", "store", "ap status"),
            "# look at the units; zqquota check first\nap status": ("read", "store", "ap status"),
            "# zqbilling | zqmigration plan\nont fn sql_work_brief": ("read", "store", "ont fn sql_work_brief"),
            "ap status # zqtrail; words": ("read", "store", "ap status"),
            "echo a#b; ap status": ("read", "store", "ap status"),
            "gh --repo zqsecretthree pr list": ("read", "git_state", "gh pr"),
            "gh -R zqsecretfour issue view 3": ("read", "git_state", "gh issue"),
            "gh zqsecretfive pr": ("read", "other", "gh #"),
            "git --git-dir zqsecretsix status": ("read", "git_state", "git status"),
            "git zqsecretseven log": ("read", "other", "git #"),
            # a program or a slot that is not known is `#`: a case pattern, an array element, a view or type that is no name
            "case $x in\n  zqcasemark)\n    ls ;;\nesac": ("read", "other", "#"),
            "case $x in\n  zqcasemark)\n    ap status ;;\nesac": ("read", "store", "ap status"),
            "arr=(\n  git zqarraymark\n  zqother\n)": ("read", "other", "git #"),
            "zqunknownprog status": ("read", "other", "#"),
            "ap zqverbmark": ("read", "other", "ap #"),
            "ont zqverbmark": ("read", "store", "ont #"),
            "ap unit zqsubmark k": ("read", "other", "ap unit #"),
            "ont action zqsubmark": ("read", "store", "ont action #"),
            "ap fn zqfnmark": ("read", "store", "ap fn #"),
            "printf '{\"view\":\"zqviewmark\"}' | ont render": ("read", "store", "ont render #"),
            "printf '{\"view\":\"units_live\"}' | ont render": ("read", "store", "ont render units_live"),
            "ont render <<'EOF'\n{\"view\":\"units_live\"}\nEOF": ("read", "store", "ont render units_live"),
            "ont render <<'EOF'\n{\"view\":\"zqviewmark\"}\nEOF": ("read", "store", "ont render #"),
            "ont search <<< '{\"object_type\":\"unit\"}'": ("read", "store", "ont search unit"),
            "ont search": ("read", "store", "ont search #"),
            "ont render --check FILE": ("read", "store", "ont render #"),
            "echo '{\"view\":\"units_live\"}'; ont render": ("read", "store", "ont render #"),
        }
        for cmd, want in table.items():
            self.assertEqual(d(cmd), want, cmd)
        stage = "/var/lib/agent-platform/units/k/wt"
        self.assertEqual(d("rg -n foo specs/", stage), ("read", "instructions", "rg"))
        self.assertEqual(d("cat crates/ap/src/x.rs", stage), ("read", "code", "cat"))
        self.assertEqual(d("rg foo crates/", stage), ("read", "code", "rg"))
        self.assertEqual(d("rg foo evals/", stage), ("read", "search", "rg"))
        self.assertEqual(d("cat /root/workspace/external/reference-docs/a.md"), ("read", "corpus", "cat"))
        self.assertEqual(d("head /root/workspace/work/t/STATE.md"), ("read", "task_files", "head"))
        self.assertEqual(d("cat README.md", stage), ("read", "instructions", "cat"))
        self.assertEqual(d("git diff -- specs/x.md", stage), ("read", "git_state", "git diff"))

    def test_tool_forms(self):
        stage = "/var/lib/agent-platform/units/k/wt/"
        table = [
            (("Read", {"file_path": "/root/.agents/AGENTS.md"}), ("read", "instructions", "/root/.agents/#")),
            (("Read", {"file_path": "/root/workspace/external/reference-docs/palantir/a.md"}),
             ("read", "corpus", "/root/workspace/external/reference-docs/palantir/a.md")),
            (("Read", {"file_path": "/root/workspace/work/t/STATE.md"}), ("read", "task_files", "<work>/#")),
            (("Read", {"file_path": PLATFORM + "crates/ap/src/x.rs"}), ("read", "code", "<wt>/crates/ap/src/x.rs")),
            (("Read", {"file_path": stage + "specs/ap/measure.md"}), ("read", "instructions", "<wt>/specs/ap/measure.md")),
            (("Read", {"file_path": stage + "evals/decision-cost/mine"}), ("read", "other", "<wt>/evals/decision-cost/mine")),
            (("Read", {"file_path": "/root/.claude/x.jsonl"}), ("read", "other", "/root/.claude/#")),
            (("Read", {}), ("read", "other", "#")),
            (("Grep", {"pattern": "p"}), ("read", "search", "#")),
            (("Grep", {"pattern": "p", "path": stage + "specs"}), ("read", "instructions", "<wt>/specs")),
            (("Glob", {"pattern": "*.md", "path": stage + "crates"}), ("read", "code", "<wt>/crates")),
            (("Edit", {"file_path": "/tmp/x"}), ("read", "other", "/tmp/#")),
            (("Edit", {"file_path": "/root/x"}), ("effect", None, None)),
            (("Write", {}), ("effect", None, None)),
            (("NotebookEdit", {"notebook_path": "/tmp/n.ipynb"}), ("read", "other", "/tmp/#")),
            (("WebFetch", {"url": "u"}), ("read", "other", "WebFetch")),
            (("Agent", {"prompt": MARK}), ("read", "other", "Agent")),
            (("Skill", {"skill": MARK}), ("read", "other", "Skill")),
            (("mcp__other__thing", {}), ("read", "other", "mcp__other__thing")),
            (("mcp__ont__ont_fn", {"name": "sql_check_host"}), ("read", "store", "ont fn sql_check_host")),
            (("mcp__ont__ont_fn", {"name": "Bad %s" % MARK}), ("read", "store", "ont fn #")),
            (("mcp__ont__ont_fn", {"name": ["x"]}), ("read", "store", "ont fn #")),
            (("mcp__ont__ont_fn", {}), ("read", "store", "ont fn #")),
            (("mcp__ont__ont_search", {"object_type": "zqtypemark"}), ("read", "store", "ont search #")),
            (("mcp__ont__ont_zqtool", {}), ("read", "store", "ont #")),
            (("mcp__ont__ont_search", {"object_type": "unit"}), ("read", "store", "ont search unit")),
            (("mcp__ont__ont_get", {"id": {"object_type": "host", "native_key": MARK}}), ("read", "store", "ont get host")),
            (("mcp__ont__ont_describe", {}), ("read", "store", "ont describe")),
            (("mcp__ont__ont_log", {}), ("read", "store", "ont log")),
            (("mcp__ont__ont_action_list", {}), ("read", "store", "ont action list")),
            (("mcp__ont__ont_action_validate", {}), ("read", "store", "ont action validate")),
            (("mcp__ont__ont_action_apply", {}), ("effect", None, None)),
        ] + [((n, {}), ("none", None, None)) for n in ("REPL", "Poll", "TaskCreate", "TaskUpdate", "TaskList", "TaskGet",
                                                        "TaskStop", "TodoWrite")]
        for (tool_name, inp), want in table:
            self.assertEqual(self.d(tool_name, inp), want, (tool_name, inp))
        self.assertEqual(self.d("Grep", {"pattern": "p"}, "/var/lib/agent-platform/units/k/wt"), ("read", "search", "<wt>/"))
        self.assertEqual(self.d("Read", {"file_path": "specs/x.md"}, "/home/u/repo"), ("read", "instructions", "/home/u/#"))
        self.assertEqual(self.d("Read", {"file_path": "x.py"}, "/home/u/repo"), ("read", "code", "/home/u/#"))
        self.assertEqual(self.d("Read", {"file_path": "x.py"}, "/root/workspace/work/s"), ("read", "task_files", "<work>/#"))


if __name__ == "__main__":
    unittest.main()
