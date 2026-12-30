"""Tests of the design suite's programs: evals/batch/design/build, judge, score and agree (specs/evals/ontology.md R13 to
R16).

Every test runs the programs against a scratch clone (the design cases, the skill and the prompts of this checkout,
committed into a new repository) and a scratch corpus whose files have known line counts; result files are written
by the tests; the store is a fake `ont` that logs each request. No model, no socket, no host store.
"""
import hashlib
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DESIGN = REPO / "evals" / "batch" / "design"
SPEC = REPO / "specs" / "evals" / "ontology.md"
PROGRAMS = ("build", "judge", "score", "agree")
MARKER = "OEC-MARKER-SESSION"
ANTI = "palantir/docs/foundry/ontology/ontology-anti-patterns.md"
CORPUS_FILES = {
    ANTI: 600,
    "palantir/docs/foundry/ontology/ontology-best-practices.md": 300,
    "palantir/docs/foundry/ontology/ontology-structural-guidance.md": 400,
    "palantir/docs/foundry/ontology/ontology-design-validation.md": 150,
}
GIT_ID = {"GIT_AUTHOR_NAME": "t", "GIT_AUTHOR_EMAIL": "t@example.invalid", "GIT_COMMITTER_NAME": "t",
          "GIT_COMMITTER_EMAIL": "t@example.invalid", "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull}
FAKE_ONT = r'''#!/usr/bin/env python3
import json, os, sys
body = json.loads(sys.stdin.read())
with open(os.environ["FAKE_ONT_LOG"], "a") as f:
    f.write(json.dumps({"argv": sys.argv[1:], "body": body, "role_env": os.environ.get("ONT_ROLE")}) + "\n")
if os.environ.get("FAKE_ONT_REFUSE"):
    print(json.dumps({"status": "refused", "code": "not_granted"}))
    sys.exit(1)
print(json.dumps({"status": "ok", "result": {"outcome": "applied"}}))
'''


def canon(v):
    return json.dumps(v, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def sha(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def git(cwd, *args):
    return subprocess.run(["git", *args], cwd=str(cwd), check=True, capture_output=True,
                          env=dict(os.environ, **GIT_ID)).stdout.decode()


def front(text):
    if not text.startswith("---\n"):
        return text
    return text[4:].partition("\n---\n")[2]


def section(body, name):
    m = re.search(r"^## " + re.escape(name) + r"\n(.*?)(?=^## |\Z)", body, re.S | re.M)
    return m.group(1).strip() if m else ""


def texts(line):
    """The texts of one request line of either form, joined."""
    v = json.loads(line)
    if "params" in v:
        p = v["params"]
        return "".join(b["text"] for b in p["system"]) + "\n" + "".join(m["content"] for m in p["messages"])
    r = v["request"]
    return "".join(p["text"] for p in r["systemInstruction"]["parts"]) + "\n" + \
        "".join(p["text"] for c in r["contents"] for p in c["parts"])


def user_text(line):
    v = json.loads(line)
    if "params" in v:
        return v["params"]["messages"][0]["content"]
    return v["request"]["contents"][0]["parts"][0]["text"]


def claude_result(key, text, kind="succeeded", stop="end_turn"):
    if kind != "succeeded":
        return canon({"custom_id": key, "result": {"type": kind}})
    return canon({"custom_id": key, "result": {"type": "succeeded", "message": {
        "model": "x", "stop_reason": stop, "content": [{"type": "text", "text": text}]}}})


def vertex_result(key, text, error=False):
    if error:
        return canon({"key": key, "request": {}, "status": "Internal error"})
    return canon({"key": key, "request": {}, "status": "", "response": {"candidates": [
        {"content": {"role": "model", "parts": [{"text": text}]}, "finishReason": "STOP"}]}})


def key_of(line):
    v = json.loads(line)
    return v.get("custom_id") or v.get("key")


class Base(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.tmp = Path(tempfile.mkdtemp(prefix="batch-design-"))
        # The corpus: a Git repository whose files have known line counts.
        corpus = cls.tmp / "reference-docs"
        for rel, n in CORPUS_FILES.items():
            p = corpus / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text("".join("line %d\n" % i for i in range(1, n + 1)))
        git(corpus, "init", "-q")
        git(corpus, "add", "-A")
        git(corpus, "commit", "-q", "-m", "corpus")
        pin = git(corpus, "rev-parse", "HEAD").strip()
        cls.corpus = corpus
        # The clone: the design cases, the skill and the prompts of this checkout.
        clone = cls.tmp / "lp"
        for rel in ("evals/ontology-design", "content/skills/ontology-engineering"):
            shutil.copytree(REPO / rel, clone / rel)
        (clone / "evals/batch/design").mkdir(parents=True)
        for name in ("answer.md", "judge.md"):
            shutil.copy(DESIGN / name, clone / "evals/batch/design" / name)
        (clone / "ci").mkdir()
        (clone / "ci/corpus-pin.txt").write_text(pin + "\n")
        # Text that is in Git but outside the index, and a session record: neither reaches a request.
        (clone / "evals/ontology-design/briefs/zz-unlisted.md").write_text(
            "---\nid: zz-unlisted\n---\n## Situation\n\n" + MARKER + "\n")
        (clone / "notes").mkdir()
        (clone / "notes/session.jsonl").write_text(json.dumps({"session": MARKER}) + "\n")
        git(clone, "init", "-q")
        git(clone, "add", "-A")
        git(clone, "commit", "-q", "-m", "fixture")
        git(clone, "update-ref", "refs/remotes/origin/main", "HEAD")
        cls.commit = git(clone, "rev-parse", "HEAD").strip()
        cls.bodies = [front(git(clone, "show", "HEAD:evals/ontology-design/" + row["brief"])).strip("\n") + "\n"
                      for row in json.loads((clone / "evals/ontology-design/index.json").read_text())]
        # A change in the checkout that is not committed is never read.
        index = json.loads((clone / "evals/ontology-design/index.json").read_text())
        cls.index = index
        first = clone / "evals/ontology-design" / index[0]["brief"]
        first.write_text(first.read_text() + "\n" + MARKER + "\n")
        cls.clone = clone
        cls.n = 0

    @classmethod
    def tearDownClass(cls):
        shutil.rmtree(cls.tmp, ignore_errors=True)

    def fresh(self, name="d"):
        type(self).n += 1
        return self.tmp / ("%s%d" % (name, type(self).n))

    def run_program(self, name, *args, env=None):
        r = subprocess.run([sys.executable, "-I", "-B", str(DESIGN / name), *map(str, args)], capture_output=True,
                           text=True, env=dict(os.environ, **(env or {})), cwd=str(self.tmp))
        self.assertEqual(r.stderr, "", (name, args))
        lines = r.stdout.splitlines()
        self.assertEqual(len(lines), 1, r.stdout)
        return r.returncode, json.loads(lines[0])

    def build(self, model, samples=3, out=None, *extra):
        out = out or self.fresh("build")
        code, answer = self.run_program("build", "--clone", self.clone, "--model", model, "--samples", samples,
                                        "--out", out, *extra)
        self.assertEqual(code, 0, answer)
        return answer, (out / "requests.jsonl").read_text().splitlines()

    def write(self, lines, name="results"):
        p = self.fresh(name).with_suffix(".jsonl")
        p.write_text("".join(x + "\n" for x in lines))
        return p

    def answered(self, model, lines, decide):
        """A result file of the answering model: `decide(brief_index, sample)` gives (kind, text) per request."""
        out, per = [], {}
        for line in lines:
            user = user_text(line)
            b = self.bodies.index(user)
            per[b] = per.get(b, 0) + 1
            kind, text = decide(b, per[b])
            if model.startswith("claude-") and kind == "cut":
                out.append(claude_result(key_of(line), text, stop="max_tokens"))
            elif model.startswith("claude-"):
                out.append(claude_result(key_of(line), text, "succeeded" if kind == "ok" else kind))
            else:
                out.append(vertex_result(key_of(line), text, error=kind != "ok"))
        return self.write(out, "answers")

    def judged(self, judge_model, lines, form):
        """The judge's results: an answer holding GOOD gets 9 points, BAD 3, TRAP 9 with a failing choice."""
        out = []
        for line in lines:
            answer = user_text(line).partition("\nAnswer:\n")[2]
            points = 9 if ("GOOD" in answer or "TRAP" in answer) else 3
            verdict = json.dumps({"points": points, "failing_choice": "TRAP" in answer, "reason": "r"})
            if form == "garbage" and "GOOD" in answer:
                verdict = "not json"
            out.append(claude_result(key_of(line), verdict) if judge_model.startswith("claude-")
                       else vertex_result(key_of(line), verdict))
        return self.write(out, "judged")


def b2_other(row):
    return "view" if row["construct"] != "view" else "grant"


def answer_text(construct, cites, word="GOOD", name="merge_time"):
    return "The decision. %s\n\nANSWER construct=%s; name=%s; cite=%s; engine=none\n" % (
        word, construct, name, ",".join(cites))


class Build(Base):
    def test_build_writes_the_line_form_of_each_family(self):
        # spec: specs/evals/ontology.md#R13
        answer, lines = self.build("claude-opus-5-5", 3)
        self.assertEqual(answer, {"status": "ok", "model": "claude-opus-5-5", "briefs": len(self.index),
                                  "requests": 3 * len(self.index), "commit": self.commit})
        bodies = {}
        for line in lines:
            v = json.loads(line)
            self.assertEqual(set(v), {"custom_id", "params"})
            p = v["params"]
            self.assertEqual(set(p), {"model", "max_tokens", "system", "messages"})
            self.assertEqual((p["model"], p["max_tokens"]), ("claude-opus-5-5", 8000))
            bodies.setdefault(canon(p), []).append(v["custom_id"])
            system = p["system"][0]["text"]
            self.assertTrue(system.rstrip("\n").splitlines()[-1].startswith("ANSWER construct=<construct>; name="))
            self.assertIn("=== content/skills/ontology-engineering/SKILL.md ===", system)
        self.assertEqual(len(bodies), len(self.index))
        for body, ids in bodies.items():
            self.assertEqual(ids, [sha(canon([json.loads(body), s])) for s in (1, 2, 3)])
        answer, lines = self.build("gemini-4-neon", 4, None, "--max-tokens", "5000")
        self.assertEqual(answer["requests"], 4 * len(self.index))
        for line in lines:
            v = json.loads(line)
            self.assertEqual(set(v), {"key", "request"})
            r = v["request"]
            self.assertEqual(set(r), {"contents", "systemInstruction", "generationConfig"})
            self.assertEqual(r["generationConfig"],
                             {"maxOutputTokens": 8192, "thinkingConfig": {"thinkingLevel": "low"}})
            self.assertEqual(r["contents"][0]["role"], "user")
        keys = [key_of(x) for x in lines]
        self.assertEqual(len(set(keys)), len(keys))
        _, carbon = self.build("gemini-4-carbon", 4, None, "--max-tokens", "5000")
        self.assertFalse(set(keys) & {key_of(x) for x in carbon})

    def test_same_input_gives_the_same_bytes(self):
        # spec: specs/evals/ontology.md#R13
        for model in ("claude-fable-5-2", "gemini-4-carbon"):
            a, b = self.fresh(), self.fresh()
            self.build(model, 3, a)
            self.build(model, 3, b)
            self.assertEqual((a / "requests.jsonl").read_bytes(), (b / "requests.jsonl").read_bytes())
        _, lines = self.build("claude-opus-5-5")
        answers = self.answered("claude-opus-5-5", lines, lambda b, s: ("ok", answer_text("property", [])))
        outs = []
        for _ in range(2):
            out = self.fresh("judge")
            code, _ = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                       "claude-opus-5-5", "--model", "gemini-4-carbon", "--out", out)
            self.assertEqual(code, 0)
            outs.append((out / "requests.jsonl").read_bytes())
        self.assertEqual(outs[0], outs[1])

    def test_no_request_holds_text_outside_the_index_a_host_path_or_the_construct(self):
        # spec: specs/evals/ontology.md#R13
        for model in ("claude-opus-5-5", "gemini-4-neon"):
            out = self.fresh()
            self.build(model, 3, out)
            data = (out / "requests.jsonl").read_text()
            self.assertNotIn(MARKER, data)
            self.assertNotIn(str(self.tmp), data)
            self.assertNotIn(str(REPO), data)
            for line in data.splitlines():
                user = user_text(line)
                self.assertFalse(user.startswith("---"), user[:40])
                self.assertNotIn("construct:", user)
                self.assertNotRegex(user, r"(?i)\bsk-ant-|api[_-]?key|BEGIN [A-Z ]*PRIVATE KEY")

    def test_the_rubric_of_a_brief_is_never_in_an_answer_request(self):
        # spec: specs/evals/ontology.md#R13
        _, claude = self.build("claude-opus-5-5")
        _, gemini = self.build("gemini-4-neon")
        decisions = []
        for row in self.index:
            body = front((REPO / "evals/ontology-design" / row["rubric"]).read_text())
            decision = section(body, "Correct decision")
            self.assertTrue(decision, row["id"])
            decisions.append(decision)
        for line in claude + gemini:
            text = texts(line)
            for decision in decisions:
                self.assertNotIn(decision, text)
                for sentence in re.split(r"(?<=\.)\s+", decision):
                    if len(sentence.split()) >= 6:
                        self.assertNotIn(sentence, text)

    def test_build_refusals_write_nothing(self):
        # spec: specs/evals/ontology.md#R13
        cases = [
            (["--model", "gpt-5", "--samples", "3"], "unknown_model"),
            (["--model", "claude-opus-5-5", "--samples", "2"], "usage"),
            (["--model", "claude-opus-5-5", "--samples", "10"], "usage"),
            (["--model", "claude-opus-5-5", "--samples", "3", "--max-tokens", "100"], "usage"),
            (["--model", "claude-Opus", "--samples", "3"], "usage"),
            (["--model", "claude-opus-5-5", "--samples", "3", "--rev", "no-such-rev"], "repo_unreadable"),
        ]
        for extra, code in cases:
            out = self.fresh()
            rc, answer = self.run_program("build", "--clone", self.clone, "--out", out, *extra)
            self.assertEqual((rc, answer), (2, {"status": code}), extra)
            self.assertFalse(out.exists())
        for clone, out in ((self.clone, self.tmp / "edu-x" / "out"), (self.tmp / "evals" / "lesson", self.fresh()),
                           (self.clone, self.tmp / "academy-y")):
            rc, answer = self.run_program("build", "--clone", clone, "--out", out, "--model", "claude-opus-5-5",
                                          "--samples", "3")
            self.assertEqual((rc, answer), (2, {"status": "academy_path"}))
            self.assertFalse(out.exists())
        rc, answer = self.run_program("build", "--clone", self.tmp, "--out", self.fresh(), "--model",
                                      "claude-opus-5-5", "--samples", "3")
        self.assertEqual((rc, answer), (2, {"status": "repo_unreadable"}))

    def test_academy_symlinks_are_refused_without_touching_targets(self):
        # spec: specs/evals/ontology.md#R13
        # Symlinks targeting Academy paths are refused before any target file system call because evals/batch/lib.py stays.
        link_root = self.fresh("academy-links")
        link_root.mkdir()
        link_edu = link_root / "link-edu"
        link_rel = link_root / "link-rel"
        link_lesson = link_root / "link-lesson"
        os.symlink(link_root / "edu-gone", link_edu)
        os.symlink("education-gone", link_rel)
        os.symlink(os.path.join("evals", "lesson"), link_lesson)
        plain = link_root / "plain-file"
        refused = (2, {"status": "academy_path"})
        for extra in (
            ["--clone", link_edu, "--out", plain],
            ["--clone", self.clone, "--out", link_edu / "out"],
            ["--clone", self.clone, "--out", plain, "--cut-from", link_rel],
            ["--clone", self.clone, "--out", plain, "--cut-from", link_lesson / "r.jsonl"],
        ):
            self.assertEqual(
                self.run_program("build", "--model", "claude-opus-5-5", "--samples", "3", *extra),
                refused,
                extra,
            )
        for extra in (
            ["--clone", link_rel, "--answers", plain, "--out", plain],
            ["--clone", self.clone, "--answers", link_edu / "answers.jsonl", "--out", plain],
            ["--clone", self.clone, "--answers", plain, "--out", link_lesson / "out"],
        ):
            self.assertEqual(
                self.run_program("judge", "--answer-model", "claude-opus-5-5", "--model", "gemini-4-carbon", *extra),
                refused,
                extra,
            )
        for extra in (
            ["--clone", link_edu, "--answers", plain, "--judged", plain],
            ["--clone", self.clone, "--answers", link_rel, "--judged", plain],
            ["--clone", self.clone, "--answers", plain, "--judged", link_lesson / "judged.jsonl"],
            ["--clone", self.clone, "--answers", plain, "--judged", plain, "--corpus", link_edu],
            ["--clone", self.clone, "--answers", plain, "--judged", plain, "--record", "--store", link_rel],
        ):
            self.assertEqual(self.run_program("score", "--model", "claude-opus-5-5", *extra), refused, extra)
        self.assertFalse(plain.exists())
        self.assertFalse(link_edu.resolve().exists())
        self.assertFalse(any(p.name.startswith(("edu-", "education-")) for p in link_root.rglob("*")))

    def test_the_answer_line_is_parsed_or_null(self):
        # spec: specs/evals/ontology.md#R13
        sys.path_importer_cache.clear()
        import importlib.machinery
        import importlib.util

        def load(name, path):
            loader = importlib.machinery.SourceFileLoader(name, str(path))
            mod = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
            loader.exec_module(mod)
            return mod

        d = load("design_common_t", DESIGN / "common.py")
        good = "x\nANSWER construct=link type; name=review_author; cite=%s:19-28,%s:500-575; engine=none\n" % (
            ANTI, ANTI)
        self.assertEqual(d.answer_line(good), {"construct": "link type", "name": "review_author",
                                               "cite": [ANTI + ":19-28", ANTI + ":500-575"], "engine": "none"})
        self.assertEqual(d.answer_line("`ANSWER construct=view; name=q; cite=%s:1-2; engine=engine/specs/ont/fn.md"
                                       "#R40`" % ANTI)["engine"], "engine/specs/ont/fn.md#R40")
        for bad in ("no line", "ANSWER construct=table; name=a; cite=%s:1-2; engine=none" % ANTI,
                    "ANSWER construct=view; name=CamelCase; cite=%s:1-2; engine=none" % ANTI,
                    "ANSWER construct=view; name=a; cite=; engine=none",
                    "ANSWER construct=view; name=a; cite=%s:1; engine=none" % ANTI,
                    "ANSWER construct=view; name=a; cite=other/x.md:1-2; engine=none",
                    "ANSWER construct=view; name=a; cite=%s:1-2" % ANTI):
            self.assertIsNone(d.answer_line(bad), bad)
        # The first line of the form is read wherever it stands: an answer cut after it still has it, a later
        # different line is ignored, and a malformed line before it does not hide it.
        first = "ANSWER construct=view; name=first_pick; cite=%s:1-2; engine=none" % ANTI
        later = "ANSWER construct=grant; name=second_pick; cite=%s:3-4; engine=none" % ANTI
        self.assertEqual(d.answer_line(first + "\n\nThe decision, cut at its lim")["name"], "first_pick")
        self.assertEqual(d.answer_line(first + "\nThe decision.\n" + later + "\n")["name"], "first_pick")
        self.assertEqual(d.answer_line("ANSWER construct=table; name=a; cite=; engine=none\nx\n" + later)["name"],
                         "second_pick")


class Judge(Base):
    def test_a_judge_of_the_answering_family_is_refused(self):
        # spec: specs/evals/ontology.md#R14
        answers = self.write([], "empty")
        for am, jm in (("claude-opus-5-5", "claude-fable-5-2"), ("gemini-4-neon", "gemini-4-carbon"),
                       ("claude-opus-5-5", "gpt-5")):
            out = self.fresh()
            rc, answer = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model", am,
                                          "--model", jm, "--out", out)
            self.assertEqual((rc, answer), (2, {"status": "same_family" if jm != "gpt-5" else "unknown_model"}))
            self.assertFalse(out.exists())

    def test_one_judge_request_per_answer_read_with_its_rubric_and_no_name(self):
        # spec: specs/evals/ontology.md#R14
        _, lines = self.build("claude-opus-5-5")
        answers = self.answered("claude-opus-5-5", lines, lambda b, s: (
            ("errored", "") if s == 3 else ("ok", answer_text("property", [ANTI + ":19-28"], "GOOD b%d s%d" % (b, s)))))
        out = self.fresh("judge")
        rc, answer = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                      "claude-opus-5-5", "--model", "gemini-4-carbon", "--out", out)
        self.assertEqual(rc, 0, answer)
        n = 2 * len(self.index)
        self.assertEqual((answer["answers"], answer["requests"], answer["counts"]["errored"]),
                         (n, n, len(self.index)))
        judge_lines = (out / "requests.jsonl").read_text().splitlines()
        self.assertEqual(len(judge_lines), n)
        for line in judge_lines:
            v = json.loads(line)
            self.assertEqual(set(v), {"key", "request"})
            self.assertEqual(v["request"]["generationConfig"]["responseMimeType"], "application/json")
            user = user_text(line)
            b = int(re.search(r"GOOD b([0-9]+)", user).group(1))
            row = self.index[b]
            rubric = front((REPO / "evals/ontology-design" / row["rubric"]).read_text())
            self.assertIn(section(rubric, "Correct decision"), user)
            self.assertNotIn(row["id"], user)
            self.assertNotIn("claude-opus-5-5", texts(line))
        # Gemini answers are judged by a Claude model in the Message Batches form, with the verdict's schema.
        _, lines = self.build("gemini-4-neon")
        answers = self.answered("gemini-4-neon", lines, lambda b, s: ("ok", answer_text("view", [])))
        out = self.fresh("judge")
        rc, answer = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                      "gemini-4-neon", "--model", "claude-opus-5-5", "--out", out)
        self.assertEqual((rc, answer["requests"]), (0, 3 * len(self.index)))
        for line in (out / "requests.jsonl").read_text().splitlines():
            p = json.loads(line)["params"]
            self.assertEqual(p["model"], "claude-opus-5-5")
            self.assertEqual(p["output_config"]["format"]["type"], "json_schema")
            self.assertEqual(p["output_config"]["format"]["schema"]["required"],
                             ["points", "failing_choice", "reason"])


    def test_the_judge_max_tokens_option_sets_the_judges_limit_and_its_key(self):
        # spec: specs/evals/ontology.md#R14
        _, lines = self.build("claude-opus-5-5")
        answers = self.answered("claude-opus-5-5", lines, lambda b, s: ("ok", answer_text("view", [], "GOOD")))

        def judge(model, *extra):
            out = self.fresh("judge")
            am = "gemini-4-neon" if model.startswith("claude-") else "claude-opus-5-5"
            rc, answer = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                          am, "--model", model, "--out", out, *extra)
            self.assertEqual(rc, 0, answer)
            return (out / "requests.jsonl").read_bytes()

        default = judge("gemini-4-carbon")
        configs = [json.loads(x)["request"]["generationConfig"] for x in default.splitlines()]
        # A Gemini judge's limit is the submitter's cap of 8192, whatever --judge-max-tokens says.
        self.assertEqual({canon(c) for c in configs},
                         {canon({"maxOutputTokens": 8192, "thinkingConfig": {"thinkingLevel": "low"},
                                 "responseMimeType": "application/json",
                                 "responseSchema": configs[0]["responseSchema"]})})
        self.assertEqual(default, judge("gemini-4-carbon", "--judge-max-tokens", "3000"))
        self.assertEqual(default, judge("gemini-4-carbon", "--judge-thinking-level", "low"))
        # A Claude judge gets it as max_tokens.
        _, lines = self.build("gemini-4-neon")
        answers = self.answered("gemini-4-neon", lines, lambda b, s: ("ok", answer_text("view", [], "GOOD")))
        self.assertEqual({json.loads(x)["params"]["max_tokens"] for x in judge("claude-opus-5-5").splitlines()},
                         {8000})
        self.assertEqual({json.loads(x)["params"]["max_tokens"]
                          for x in judge("claude-opus-5-5", "--judge-max-tokens", "1024").splitlines()}, {1024})
        for bad in ("1023", "8001", "x", ""):
            out = self.fresh()
            rc, answer = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                          "gemini-4-neon", "--model", "claude-opus-5-5", "--out", out,
                                          "--judge-max-tokens", bad)
            self.assertEqual((rc, answer), (2, {"status": "usage"}), bad)
            self.assertFalse(out.exists())

    def test_the_thinking_level_is_a_gemini_requests_with_the_submitters_cap(self):
        # spec: specs/evals/ontology.md#R13
        # spec: specs/evals/ontology.md#R14
        def config(lines):
            return {canon({k: v for k, v in json.loads(x)["request"]["generationConfig"].items()
                           if k in ("maxOutputTokens", "thinkingConfig")}) for x in lines}

        def gc(level):
            return {canon({"maxOutputTokens": 8192, "thinkingConfig": {"thinkingLevel": level}})}

        _, default = self.build("gemini-4-neon")
        self.assertEqual(config(default), gc("low"))
        self.assertNotIn("thinkingBudget", "".join(default))
        self.assertEqual(default, self.build("gemini-4-neon", 3, None, "--thinking-level", "low")[1])
        # --max-tokens is not read for a gemini-* id.
        self.assertEqual(default, self.build("gemini-4-neon", 3, None, "--max-tokens", "5000")[1])
        levels = {}
        for level in ("minimal", "low", "medium", "high"):
            _, got = self.build("gemini-4-carbon", 3, None, "--thinking-level", level)
            self.assertEqual(config(got), gc(level))
            levels[level] = {key_of(x) for x in got}
        # The level is in the request and so in the key.
        for x in levels:
            for y in levels:
                if x != y:
                    self.assertFalse(levels[x] & levels[y], (x, y))
        # A claude-* id ignores it: the same bytes for every level, and its limit keeps 8000.
        a, b = self.fresh(), self.fresh()
        self.build("claude-opus-5-5", 3, a)
        self.build("claude-opus-5-5", 3, b, "--thinking-level", "high")
        self.assertEqual((a / "requests.jsonl").read_bytes(), (b / "requests.jsonl").read_bytes())
        # Another level, or a removed budget option, is usage with nothing written.
        for model, extra in (("gemini-4-neon", ["--thinking-level", "max"]),
                             ("gemini-4-neon", ["--thinking-level", "LOW"]),
                             ("gemini-4-neon", ["--thinking-level", ""]),
                             ("gemini-4-neon", ["--thinking-budget", "1024"]),
                             ("gemini-4-neon", ["--max-tokens", "8001"]),
                             ("claude-opus-5-5", ["--thinking-level", "none"]),
                             ("claude-opus-5-5", ["--thinking-budget", "0"])):
            out = self.fresh()
            rc, answer = self.run_program("build", "--clone", self.clone, "--out", out, "--model", model,
                                          "--samples", "3", *extra)
            self.assertEqual((rc, answer), (2, {"status": "usage"}), (model, extra))
            self.assertFalse(out.exists())
        # judge: --thinking-level rebuilds the Gemini answers' keys.
        _, high = self.build("gemini-4-neon", 3, None, "--thinking-level", "high")
        answers = self.answered("gemini-4-neon", high, lambda b, s: ("ok", answer_text("view", [], "GOOD")))

        def judge(answer_model, model, *extra):
            out = self.fresh("judge")
            rc, answer = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                          answer_model, "--model", model, "--out", out, *extra)
            return rc, answer, out / "requests.jsonl"

        rc, answer, _ = judge("gemini-4-neon", "claude-opus-5-5")
        self.assertEqual((rc, answer["requests"], answer["counts"]["stale"]), (0, 0, len(high)))
        rc, answer, path = judge("gemini-4-neon", "claude-opus-5-5", "--thinking-level", "high")
        self.assertEqual((rc, answer["requests"]), (0, len(high)), answer)
        # A Claude judge ignores --judge-thinking-level.
        rc, _, other = judge("gemini-4-neon", "claude-opus-5-5", "--thinking-level", "high",
                             "--judge-thinking-level", "minimal")
        self.assertEqual(path.read_bytes(), other.read_bytes())
        for extra in (["--answer-thinking-budget", "0"], ["--thinking-budget", "0"],
                      ["--judge-thinking-budget", "0"], ["--thinking-level", "x"]):
            rc, answer, path = judge("gemini-4-neon", "claude-opus-5-5", *extra)
            self.assertEqual((rc, answer, path.parent.exists()), (2, {"status": "usage"}, False), extra)
        # A Gemini judge: 8192 and --judge-thinking-level.
        _, lines = self.build("claude-opus-5-5")
        answers = self.answered("claude-opus-5-5", lines, lambda b, s: ("ok", answer_text("view", [], "GOOD")))
        rc, _, path = judge("claude-opus-5-5", "gemini-4-carbon", "--judge-thinking-level", "medium")
        self.assertEqual(rc, 0)
        got = path.read_text().splitlines()
        self.assertEqual(len(got), len(lines))
        self.assertEqual(config(got), gc("medium"))
        rc, _, path = judge("claude-opus-5-5", "gemini-4-carbon")
        self.assertEqual(config(path.read_text().splitlines()), gc("low"))
        for extra in (["--judge-thinking-level", "8192"], ["--judge-max-tokens", "8001"],
                      ["--judge-thinking-budget", "1024"]):
            rc, answer, path = judge("claude-opus-5-5", "gemini-4-carbon", *extra)
            self.assertEqual((rc, answer, path.parent.exists()), (2, {"status": "usage"}, False), extra)


class Score(Base):
    def setUp(self):
        self.log = self.fresh("ont").with_suffix(".log")
        self.ont = self.tmp / "fake-ont"
        if not self.ont.exists():
            self.ont.write_text(FAKE_ONT)
            self.ont.chmod(0o755)

    def round(self, model, judge_model, decide, judged_form="ok", *extra):
        _, lines = self.build(model)
        answers = self.answered(model, lines, decide)
        out = self.fresh("judge")
        rc, _ = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model", model,
                                 "--model", judge_model, "--out", out, *extra)
        self.assertEqual(rc, 0)
        judged = self.judged(judge_model, (out / "requests.jsonl").read_text().splitlines(), judged_form)
        return answers, judged

    def score(self, model, answers, judged, *extra, env=None):
        return self.run_program("score", "--clone", self.clone, "--answers", answers, "--judged", judged, "--model",
                                model, "--corpus", self.corpus, *extra, env=env)

    def test_score_counts_correct_briefs_constructs_and_unresolved_citations(self):
        # spec: specs/evals/ontology.md#R15
        def decide(b, s):
            row = self.index[b]
            if b == 0:
                return ("ok", answer_text(row["construct"], [ANTI + ":19-28"], "GOOD")) if s == 1 else \
                    ("ok", answer_text(row["construct"], [ANTI + ":19-28"], "BAD"))
            if b == 1:
                return [("ok", "no canonical line GOOD"), ("errored", ""),
                        ("ok", answer_text("grant", [ANTI + ":590-610", "palantir/docs/x.md:1-2"], "TRAP"))][s - 1]
            if b == 2:
                other = b2_other(row)
                return "ok", answer_text(other if s == 3 else row["construct"], [ANTI + ":19-28"], "GOOD")
            return "ok", answer_text(row["construct"], [ANTI + ":1-600"], "GOOD")
        answers, judged = self.round("claude-opus-5-5", "gemini-4-carbon", decide)
        rc, out = self.score("claude-opus-5-5", answers, judged)
        self.assertEqual(rc, 0, out)
        briefs = {b["id"]: b for b in out["briefs"]}
        ids = [row["id"] for row in self.index]
        self.assertEqual(sorted(briefs), sorted(ids))
        b0, b1, b2 = (briefs[i] for i in ids[:3])
        self.assertEqual((b0["samples"], b0["correct"], b0["constructs"], b0["agreement"]),
                         (3, 1, {self.index[0]["construct"]: 3}, 1.0))
        # A missing ANSWER line and a stopped sample are construct null; a failing choice is not correct.
        self.assertEqual((b1["correct"], b1["constructs"], b1["agreement"]), (1, {"grant": 1, "null": 2}, 0.3333))
        self.assertEqual(b2["correct"], 3)
        self.assertEqual(b2["agreement"], 0.6667)
        self.assertEqual(out["correct_briefs"], len(ids) - 2)
        self.assertEqual(out["stopped"], 1)
        self.assertEqual(out["unresolved"], [{"brief": ids[1], "sample": 3, "cite": ANTI + ":590-610"},
                                             {"brief": ids[1], "sample": 3, "cite": "palantir/docs/x.md:1-2"}])
        # Judged correct, yet the construct of the line is not the brief's (or there is no line).
        self.assertEqual([(d["brief"], d["sample"], d["construct"]) for d in out["judge_disagreements"]],
                         [(ids[1], 1, None), (ids[2], 3, b2_other(self.index[2]))])
        self.assertNotIn("recorded", out)

    def test_score_reads_vertex_predictions_and_an_unreadable_verdict_is_not_correct(self):
        # spec: specs/evals/ontology.md#R15
        answers, judged = self.round("gemini-4-neon", "claude-opus-5-5",
                                     lambda b, s: ("ok", answer_text(self.index[b]["construct"], [ANTI + ":19-28"],
                                                                     "GOOD" if b % 2 else "BAD")))
        rc, out = self.score("gemini-4-neon", answers, judged)
        self.assertEqual(rc, 0, out)
        odd = sum(1 for b in range(len(self.index)) if b % 2)
        self.assertEqual((out["correct_briefs"], out["unresolved"], out["stopped"]), (odd, [], 0))
        self.assertTrue(all(b["agreement"] == 1.0 for b in out["briefs"]))
        answers, judged = self.round("gemini-4-neon", "claude-opus-5-5",
                                     lambda b, s: ("ok", answer_text("view", [], "GOOD")), judged_form="garbage")
        rc, out = self.score("gemini-4-neon", answers, judged)
        self.assertEqual((rc, out["correct_briefs"], out["unjudged"]), (0, 0, 3 * len(self.index)))

    def test_score_finds_the_verdicts_of_the_judge_max_tokens_given_to_judge(self):
        # spec: specs/evals/ontology.md#R14
        # spec: specs/evals/ontology.md#R15
        answers, judged = self.round("gemini-4-neon", "claude-opus-5-5",
                                     lambda b, s: ("ok", answer_text(self.index[b]["construct"], [ANTI + ":19-28"])),
                                     "ok", "--judge-max-tokens", "4000")
        n = len(self.index)
        rc, out = self.score("gemini-4-neon", answers, judged, "--judge-max-tokens", "4000")
        self.assertEqual((rc, out["correct_briefs"], out["unjudged"]), (0, n, 0))
        rc, out = self.score("gemini-4-neon", answers, judged)
        self.assertEqual((rc, out["correct_briefs"], out["unjudged"], out["counts"]["judged"]["stale"]),
                         (0, 0, 3 * n, 3 * n))
        # A Gemini judge's key does not read --judge-max-tokens (its maxOutputTokens is 8192).
        answers, judged = self.round("claude-opus-5-5", "gemini-4-carbon",
                                     lambda b, s: ("ok", answer_text(self.index[b]["construct"], [ANTI + ":19-28"])),
                                     "ok", "--judge-max-tokens", "4000")
        rc, out = self.score("claude-opus-5-5", answers, judged)
        self.assertEqual((rc, out["correct_briefs"], out["unjudged"]), (0, n, 0))
        rc, out = self.score("gemini-4-neon", answers, judged, "--judge-max-tokens", "900")
        self.assertEqual((rc, out), (2, {"status": "usage"}))

    def test_score_finds_the_keys_of_the_thinking_levels_given(self):
        # spec: specs/evals/ontology.md#R15
        model, judge_model = "gemini-4-neon", "claude-opus-5-5"
        _, lines = self.build(model, 3, None, "--thinking-level", "medium")
        answers = self.answered(model, lines, lambda b, s: ("ok", answer_text(self.index[b]["construct"],
                                                                              [ANTI + ":19-28"])))
        out = self.fresh("judge")
        rc, _ = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model", model,
                                 "--model", judge_model, "--out", out, "--thinking-level", "medium")
        self.assertEqual(rc, 0)
        judged = self.judged(judge_model, (out / "requests.jsonl").read_text().splitlines(), "ok")
        n = len(self.index)
        rc, got = self.score(model, answers, judged, "--thinking-level", "medium")
        self.assertEqual((rc, got["correct_briefs"], got["stopped"]), (0, n, 0))
        rc, got = self.score(model, answers, judged)
        self.assertEqual((rc, got["correct_briefs"], got["stopped"]), (0, 0, 3 * n))
        # A Gemini judge's level is in its key.
        answers, judged = self.round("claude-opus-5-5", "gemini-4-carbon",
                                     lambda b, s: ("ok", answer_text(self.index[b]["construct"], [ANTI + ":19-28"])),
                                     "ok", "--judge-thinking-level", "high")
        rc, got = self.score("claude-opus-5-5", answers, judged, "--judge-thinking-level", "high")
        self.assertEqual((rc, got["correct_briefs"], got["unjudged"]), (0, n, 0))
        rc, got = self.score("claude-opus-5-5", answers, judged)
        self.assertEqual((rc, got["correct_briefs"], got["unjudged"]), (0, 0, 3 * n))
        for extra in (["--judge-thinking-level", "max"], ["--judge-thinking-budget", "0"],
                      ["--thinking-budget", "0"], ["--judge-max-tokens", "8001"]):
            rc, got = self.score("claude-opus-5-5", answers, judged, *extra)
            self.assertEqual((rc, got), (2, {"status": "usage"}), extra)

    def test_score_refusals(self):
        # spec: specs/evals/ontology.md#R15
        answers = self.write([], "empty")
        rc, out = self.score("claude-opus-5-5", answers, self.tmp / "missing.jsonl")
        self.assertEqual((rc, out), (2, {"status": "results_unreadable"}))
        rc, out = self.run_program("score", "--clone", self.clone, "--answers", answers, "--judged", answers,
                                   "--model", "claude-opus-5-5", "--corpus", self.tmp / "nothing")
        self.assertEqual((rc, out), (2, {"status": "corpus_unreadable"}))
        rc, out = self.score("claude-opus-5-5", answers, answers, "--store", self.tmp / "s")
        self.assertEqual((rc, out), (2, {"status": "usage"}))
        rc, out = self.score("claude-opus-5-5", answers, self.tmp / "edu-q" / "j.jsonl")
        self.assertEqual((rc, out), (2, {"status": "academy_path"}))

    def test_record_applies_one_record_eval_run_a_model(self):
        # spec: specs/evals/ontology.md#R16
        answers, judged = self.round("claude-fable-5-2", "gemini-4-carbon",
                                     lambda b, s: ("ok", answer_text(self.index[b]["construct"], [ANTI + ":19-28"],
                                                                     "GOOD" if b < 5 else "BAD")))
        env = {"ONT_BIN": str(self.ont), "FAKE_ONT_LOG": str(self.log), "ONT_ROLE": "lead", "ONT_AGENT": "someone"}
        rc, out = self.score("claude-fable-5-2", answers, judged, "--record", "--store", self.tmp / "store",
                             "--cost-usd", "1.25", env=env)
        self.assertEqual(rc, 0, out)
        calls = [json.loads(x) for x in self.log.read_text().splitlines()]
        self.assertEqual(len(calls), 1)
        call = calls[0]
        self.assertEqual(call["argv"], ["--store", str(self.tmp / "store"), "action", "apply", "--client",
                                        "batch-design"])
        self.assertIsNone(call["role_env"])
        body = call["body"]
        self.assertEqual((body["action_type"], body["role"], body["agent"]), ("record_eval_run", "measure",
                                                                              "batch-design"))
        n = len(self.index)
        self.assertEqual(body["parameters"], {"suite": "oec-design-briefs", "target_model": "claude-fable-5-2",
                                              "effort": "batch", "passed": 5, "failed": n - 5, "stopped": 0,
                                              "score_bps": 50000 // n, "cost_usd_micros": 1250000})
        self.assertEqual(out["recorded"]["outcome"], "applied")
        # The same score again sends the same request id, so the store answers already_applied.
        rc, again = self.score("claude-fable-5-2", answers, judged, "--record", "--store", self.tmp / "store",
                               "--cost-usd", "1.25", env=env)
        calls = [json.loads(x) for x in self.log.read_text().splitlines()]
        self.assertEqual(calls[1]["body"]["request_id"], body["request_id"])
        rc, refused = self.score("claude-fable-5-2", answers, judged, "--record",
                                 env=dict(env, FAKE_ONT_REFUSE="1"))
        self.assertEqual((rc, refused), (3, {"status": "store_failed"}))
        self.assertTrue(re.fullmatch(r"od-[0-9a-f]{40}", body["request_id"]))
        # The schema holds the action and the role holds it (specs/ap/roles.md R2).
        schema = json.loads((REPO / "ontology/work.schema.json").read_text())
        self.assertIn("record_eval_run", schema["action_types"])
        self.assertEqual(set(schema["action_types"]["record_eval_run"]["parameters"]), set(body["parameters"]))
        grants = [g for g in schema["grants"] if g.get("role") == "measure"]
        self.assertEqual(len(grants), 1)
        self.assertIn("record_eval_run", grants[0]["actions"])

    def test_agree_gives_the_share_of_the_most_frequent_construct(self):
        # spec: specs/evals/ontology.md#R15
        outs = []
        for model, judge, pick in (("claude-opus-5-5", "gemini-4-carbon", lambda b, s: self.index[b]["construct"]),
                                   ("gemini-4-neon", "claude-opus-5-5",
                                    lambda b, s: "grant" if b == 0 else self.index[b]["construct"])):
            answers, judged = self.round(model, judge, lambda b, s, pick=pick: ("ok", answer_text(
                pick(b, s), [ANTI + ":19-28"], "GOOD")))
            rc, out = self.score(model, answers, judged)
            self.assertEqual(rc, 0)
            p = self.fresh("score").with_suffix(".json")
            p.write_text(json.dumps(out) + "\n")
            outs.append(p)
        rc, out = self.run_program("agree", *outs)
        self.assertEqual(rc, 0, out)
        self.assertEqual(out["models"], ["claude-opus-5-5", "gemini-4-neon"])
        rows = {b["id"]: b for b in out["briefs"]}
        first = rows[self.index[0]["id"]]
        self.assertEqual((first["samples"], first["agreement"]), (6, 0.5))
        self.assertEqual(out["under"], [self.index[0]["id"]] if self.index[0]["construct"] != "grant" else [])
        self.assertTrue(all(rows[r["id"]]["agreement"] == 1.0 for r in self.index[1:]))
        self.assertEqual(self.run_program("agree"), (2, {"status": "usage"}))
        bad = self.fresh("bad").with_suffix(".json")
        bad.write_text("{}\n")
        self.assertEqual(self.run_program("agree", bad), (2, {"status": "score_unreadable"}))
        self.assertEqual(self.run_program("agree", outs[0], outs[0]), (2, {"status": "usage"}))


class Cut(Base):
    """An answer that stopped at max_tokens is unmeasured, not incorrect (R13 to R16)."""
    N = "2000"

    def setUp(self):
        self.log = self.fresh("ont").with_suffix(".log")
        self.ont = self.tmp / "fake-ont"
        if not self.ont.exists():
            self.ont.write_text(FAKE_ONT)
            self.ont.chmod(0o755)

    def decide(self, b, s):
        row = self.index[b]
        good = answer_text(row["construct"], [ANTI + ":19-28"], "GOOD")
        if b == 0:
            return ("cut", "partial GOOD")
        if b == 1:
            return ("cut", "partial") if s == 3 else ("ok", good)
        if b == 2:
            return [("ok", good), ("ok", answer_text(row["construct"], [ANTI + ":19-28"], "BAD")),
                    ("cut", "partial")][s - 1]
        if b == 3:
            return ("cut", "partial") if s == 3 else ("ok", answer_text(row["construct"], [ANTI + ":19-28"], "BAD"))
        return "ok", good

    def first_round(self, model="claude-opus-5-5", judge="gemini-4-carbon"):
        _, lines = self.build(model, 3, None, "--max-tokens", self.N)
        answers = self.answered(model, lines, self.decide)
        out = self.fresh("judge")
        rc, _ = self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model", model,
                                 "--model", judge, "--out", out, "--max-tokens", self.N)
        self.assertEqual(rc, 0)
        judged = self.judged(judge, (out / "requests.jsonl").read_text().splitlines(), "ok")
        return answers, judged

    def retry(self, answers, decide, model="claude-opus-5-5", judge="gemini-4-carbon"):
        out = self.fresh("cut")
        rc, got = self.run_program("build", "--clone", self.clone, "--model", model, "--samples", 3, "--out", out,
                                   "--max-tokens", self.N, "--cut-from", answers)
        self.assertEqual(rc, 0, got)
        lines = (out / "requests.jsonl").read_text().splitlines()
        retry = self.answered(model, lines, decide)
        jout = self.fresh("judge")
        rc, _ = self.run_program("judge", "--clone", self.clone, "--answers", retry, "--answer-model", model,
                                 "--model", judge, "--out", jout, "--max-tokens", str(2 * int(self.N)))
        self.assertEqual(rc, 0)
        judged = self.judged(judge, (jout / "requests.jsonl").read_text().splitlines(), "ok")
        return retry, judged

    def score(self, answers, judged, *extra, env=None, model="claude-opus-5-5"):
        return self.run_program("score", "--clone", self.clone, "--answers", answers, "--judged", judged, "--model",
                                model, "--corpus", self.corpus, "--max-tokens", self.N, *extra, env=env)

    def test_cut_from_writes_the_cut_samples_again_at_twice_the_limit(self):
        # spec: specs/evals/ontology.md#R13
        answers, _ = self.first_round()
        out = self.fresh("cut")
        rc, got = self.run_program("build", "--clone", self.clone, "--model", "claude-opus-5-5", "--samples", 3,
                                   "--out", out, "--max-tokens", self.N, "--cut-from", answers)
        self.assertEqual((rc, got["status"], got["requests"], got["cut"], got["max_tokens"], got["briefs"]),
                         (0, "ok", 6, 6, 4000, 4), got)
        self.assertEqual(got["commit"], self.commit)
        self.assertEqual(oct((out / "requests.jsonl").stat().st_mode & 0o777), "0o600")
        lines = (out / "requests.jsonl").read_text().splitlines()
        # Keyed as build keys any request: they are lines of a run at the doubled limit.
        _, full = self.build("claude-opus-5-5", 3, None, "--max-tokens", "4000")
        wanted = {key_of(x): x for x in full}
        self.assertEqual(len(lines), 6)
        for x in lines:
            self.assertEqual(wanted[key_of(x)], x)
            self.assertEqual(json.loads(x)["params"]["max_tokens"], 4000)
        self.assertEqual(len({user_text(x) for x in lines}), 4)
        # Nothing cut: no request and an empty file.
        _, plain = self.build("claude-opus-5-5", 3, None, "--max-tokens", self.N)
        done = self.answered("claude-opus-5-5", plain, lambda b, s: ("ok", "x"))
        out = self.fresh("cut")
        rc, got = self.run_program("build", "--clone", self.clone, "--model", "claude-opus-5-5", "--samples", 3,
                                   "--out", out, "--max-tokens", self.N, "--cut-from", done)
        self.assertEqual((rc, got["requests"], got["cut"], got["max_tokens"]), (0, 0, 0, 4000))
        self.assertEqual((out / "requests.jsonl").read_text(), "")
        # build without --cut-from writes what it wrote.
        self.assertEqual(self.build("claude-opus-5-5", 3, None, "--max-tokens", self.N)[1], plain)

    def test_cut_from_refusals_write_nothing(self):
        # spec: specs/evals/ontology.md#R13
        answers, _ = self.first_round()
        for model, tokens in (("gemini-4-neon", self.N), ("claude-opus-5-5", "8001")):
            out = self.fresh("cut")
            rc, got = self.run_program("build", "--clone", self.clone, "--model", model, "--samples", 3, "--out",
                                       out, "--max-tokens", tokens, "--cut-from", answers)
            self.assertEqual((rc, got), (2, {"status": "usage"}), model)
            self.assertFalse(out.exists(), model)
        rc, got = self.run_program("build", "--clone", self.clone, "--model", "claude-opus-5-5", "--samples", 3,
                                   "--out", self.fresh("cut"), "--max-tokens", self.N, "--cut-from", self.tmp / "m")
        self.assertEqual((rc, got), (2, {"status": "results_unreadable"}))

    def test_cut_samples_are_unmeasured_and_the_bar_is_over_the_measured_briefs(self):
        # spec: specs/evals/ontology.md#R15
        answers, judged = self.first_round()
        rc, out = self.score(answers, judged)
        self.assertEqual(rc, 0, out)
        n = len(self.index)
        # Brief 0 (3 cut) and brief 2 (1 correct, 1 cut) can still change; brief 1 holds, brief 3 cannot be right.
        self.assertEqual((out["cut"], out["stopped"], out["unjudged"]), (6, 0, 0))
        self.assertEqual(out["correct_briefs"], 1 + (n - 4))
        self.assertEqual(out["measured_briefs"], n - 2)
        self.assertEqual(out["bar_measured"], {"correct": n - 3, "measured": n - 2})
        self.assertEqual(out["correct_briefs"], out["bar_measured"]["correct"])
        by = {b["id"]: b for b in out["briefs"]}
        self.assertEqual(by[self.index[0]["id"]]["constructs"], {"null": 3})
        self.assertEqual(set(by[self.index[0]["id"]]), {"id", "samples", "correct", "constructs", "agreement"})
        self.assertEqual(out["counts"]["answers"]["unreadable"], 6)
        self.assertNotIn("retry_answers", out["counts"])

    def test_cut_samples_are_read_from_their_retry_and_one_cut_twice_stays_unmeasured(self):
        # spec: specs/evals/ontology.md#R15
        answers, judged = self.first_round()
        n = len(self.index)

        def again(b, s):
            row = self.index[b]
            if b == 0:
                return ("cut", "partial") if s == 1 else ("ok", answer_text(row["construct"], [ANTI + ":19-28"]))
            return "ok", answer_text(row["construct"], [ANTI + ":19-28"], "GOOD")
        retry, retry_judged = self.retry(answers, again)
        rc, out = self.score(answers, judged, "--retry-answers", retry, "--retry-judged", retry_judged)
        self.assertEqual(rc, 0, out)
        by = {b["id"]: b for b in out["briefs"]}
        ids = [r["id"] for r in self.index]
        # Brief 0: two read, both GOOD, one cut twice; brief 2: its cut sample is now correct; brief 3: still not.
        self.assertEqual((by[ids[0]]["correct"], by[ids[0]]["constructs"]), (2, {self.index[0]["construct"]: 2,
                                                                                  "null": 1}))
        self.assertEqual((by[ids[2]]["correct"], by[ids[3]]["correct"]), (2, 1))
        self.assertEqual((out["cut"], out["stopped"], out["unjudged"]), (1, 0, 0))
        self.assertEqual(out["correct_briefs"], n - 1)
        self.assertEqual(out["measured_briefs"], n)
        self.assertEqual(out["bar_measured"], {"correct": n - 1, "measured": n})
        self.assertEqual(out["counts"]["retry_answers"]["read"], 5)
        # The retry's keys are those at twice the limit: read at another limit it finds none.
        rc, other = self.run_program("score", "--clone", self.clone, "--answers", answers, "--judged", judged,
                                     "--model", "claude-opus-5-5", "--corpus", self.corpus, "--max-tokens", "1500",
                                     "--retry-answers", retry, "--retry-judged", retry_judged)
        self.assertEqual(rc, 0)
        self.assertEqual(other["correct_briefs"], 0)

    def test_retry_answers_and_retry_judged_come_both_or_neither(self):
        # spec: specs/evals/ontology.md#R15
        answers, judged = self.first_round()
        for extra in (["--retry-answers", answers], ["--retry-judged", judged]):
            self.assertEqual(self.score(answers, judged, *extra), (2, {"status": "usage"}), extra)
        self.assertEqual(self.score(answers, judged, "--retry-answers", answers, "--retry-judged", judged,
                                    model="gemini-4-neon"), (2, {"status": "usage"}))
        self.assertEqual(self.run_program("score", "--clone", self.clone, "--answers", answers, "--judged", judged,
                                          "--model", "claude-opus-5-5", "--corpus", self.corpus, "--max-tokens",
                                          "9000", "--retry-answers", answers, "--retry-judged", judged),
                         (2, {"status": "usage"}))
        for extra in (["--max-tokens", "16001"], ):
            self.assertEqual(self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model",
                                              "claude-opus-5-5", "--model", "gemini-4-carbon", "--out",
                                              self.fresh("judge"), *extra), (2, {"status": "usage"}))

    def test_a_run_with_no_cut_sample_reports_and_records_the_base(self):
        # spec: specs/evals/ontology.md#R15
        # spec: specs/evals/ontology.md#R16
        _, lines = self.build("claude-fable-5-2")
        answers = self.answered("claude-fable-5-2", lines, lambda b, s: (
            "errored" if (b, s) == (4, 1) else "ok",
            answer_text(self.index[b]["construct"], [ANTI + ":19-28"], "GOOD" if b < 5 else "BAD")))
        out = self.fresh("judge")
        self.run_program("judge", "--clone", self.clone, "--answers", answers, "--answer-model", "claude-fable-5-2",
                         "--model", "gemini-4-carbon", "--out", out)
        judged = self.judged("gemini-4-carbon", (out / "requests.jsonl").read_text().splitlines(), "ok")
        env = {"ONT_BIN": str(self.ont), "FAKE_ONT_LOG": str(self.log)}
        rc, got = self.run_program("score", "--clone", self.clone, "--answers", answers, "--judged", judged,
                                   "--model", "claude-fable-5-2", "--corpus", self.corpus, "--record", "--store",
                                   self.tmp / "store", env=env)
        self.assertEqual(rc, 0, got)
        n = len(self.index)
        self.assertEqual((got["cut"], got["measured_briefs"], got["stopped"], got["correct_briefs"]), (0, n, 1, 5))
        self.assertEqual(got["bar_measured"], {"correct": 5, "measured": n})
        params = json.loads(self.log.read_text().splitlines()[0])["body"]["parameters"]
        self.assertEqual((params["passed"], params["failed"], params["stopped"], params["score_bps"]),
                         (5, n - 5, 1, 50000 // n))

    def test_record_counts_the_measured_briefs_and_the_cut_samples(self):
        # spec: specs/evals/ontology.md#R16
        answers, judged = self.first_round()
        env = {"ONT_BIN": str(self.ont), "FAKE_ONT_LOG": str(self.log)}
        rc, got = self.score(answers, judged, "--record", "--store", self.tmp / "store", env=env)
        self.assertEqual(rc, 0, got)
        n = len(self.index)
        params = json.loads(self.log.read_text().splitlines()[0])["body"]["parameters"]
        self.assertEqual((params["passed"], params["failed"], params["stopped"], params["score_bps"]),
                         (n - 3, 1, 6, 10000 * (n - 3) // (n - 2)))


class Programs(unittest.TestCase):
    def test_the_programs_are_executable_and_open_no_socket(self):
        # spec: specs/evals/ontology.md#R13
        for name in PROGRAMS:
            self.assertTrue(os.access(DESIGN / name, os.X_OK), name)
        for p in sorted(DESIGN.iterdir()):
            if p.suffix == ".md" or not p.is_file():
                continue
            text = p.read_text()
            self.assertNotRegex(text, r"(?m)^\s*(?:import|from)\s+(?:socket|urllib|http|ssl|requests)\b", p.name)
        # The evals job is loaded by path and not changed: its builder still names its own common file.
        self.assertIn('os.path.join(HERE, "..", "evals", "common.py")', (DESIGN / "build").read_text())

    def test_the_spec_holds_the_canonical_line_the_judge_the_scoring_and_the_record(self):
        # spec: specs/evals/ontology.md#R13
        # spec: specs/evals/ontology.md#R14
        # spec: specs/evals/ontology.md#R15
        # spec: specs/evals/ontology.md#R16
        text = SPEC.read_text()
        rule_text = lambda n: (m := re.search(r"^- R%d \[draft\]: (.*(?:\n  .*)*)" % n, text, re.M)) and " ".join(m.group(1).split())
        for n, words in ((13, "ANSWER construct="), (14, "same_family"), (15, "points"),
                         (16, "record_eval_run")):
            body = rule_text(n)
            self.assertIsNotNone(body, n)
            self.assertIn(words, body)
        prompt = (DESIGN / "answer.md").read_text().rstrip("\n").splitlines()[-1]
        self.assertTrue(prompt.startswith("ANSWER construct=<construct>; name=<snake_case>; cite=palantir/"))
        # The prompt asks for the line first and last, so that an answer cut at its limit still carries it.
        self.assertIn("The first line of your answer and its last line", (DESIGN / "answer.md").read_text())
        for n, words in ((13, "first line of the answer that matches"), (14, "--judge-max-tokens"),
                         (15, "--judge-max-tokens")):
            self.assertIn(words, rule_text(n))

    def test_exportable_parameters(self):
        # The export rule of evals/batch/README.md lives in evals/batch/lib.py, which stays.
        import importlib.machinery
        import importlib.util

        lib_path = REPO / "evals" / "batch" / "lib.py"
        loader = importlib.machinery.SourceFileLoader("batch_lib_t", str(lib_path))
        lib = importlib.util.module_from_spec(importlib.util.spec_from_loader("batch_lib_t", loader))
        loader.exec_module(lib)
        schema = lib.load_work_schema()
        self.assertEqual(schema, json.loads((REPO / "ontology" / "work.schema.json").read_text()))
        self.assertEqual(lib.EXPORT, {"export": True})
        want = {"set_hold": {"subject", "until", "scope"}, "stop_unit": {"unit", "cause"},
                "lift_hold": {"hold", "owner_word"}, "waive_criterion": {"criterion", "by", "reason"},
                "approve_unit": {"unit", "head", "reason"}, "note_intent": {"intent"},
                "withdraw_question": {"question", "session"}}
        for action, params in want.items():
            self.assertEqual(lib.exportable_parameters(schema, action), params, action)
        rr = lib.exportable_parameters(schema, "record_request")
        self.assertTrue(rr and not rr & {"words", "reading"})
        self.assertEqual(rr, set(schema["action_types"]["record_request"]["parameters"]) - {"words", "reading"})
        self.assertTrue(lib.names_parameter({"a": ["$p.sub"]}, "p"))
        self.assertFalse(lib.names_parameter("$p2", "p"))
        # Fail closed: an action the schema does not declare, or a rule on an undeclared type.
        for action in ("no_such_action",):
            with self.assertRaises(lib.Refuse) as e:
                lib.exportable_parameters(schema, action)
            self.assertEqual(e.exception.answer, {"status": "schema_unreadable"})
        broken = json.loads(json.dumps(schema))
        broken["action_types"]["set_hold"]["rules"][0]["create_object"] = "nothing"
        with self.assertRaises(lib.Refuse) as e:
            lib.exportable_parameters(broken, "set_hold")
        self.assertEqual(e.exception.answer, {"status": "schema_unreadable"})
        row = {"action_id": "a", "parameters": {"subject": 1, "effect": 2, "until": 3, "extra": 4}}
        self.assertEqual(lib.scrub_parameters(row, lib.exportable_parameters(schema, "set_hold")),
                         {"action_id": "a", "parameters": {"subject": 1, "until": 3}})


if __name__ == "__main__":
    unittest.main()
