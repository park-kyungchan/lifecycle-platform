"""The form of the design cases under evals/ontology-design (specs/evals/ontology.md R8, R9).

A design case is a brief (briefs/<id>.md), a rubric (rubrics/<id>.md) and a row of index.json. These tests read the
files only; the corpus ranges are resolved by ci/check-citations.py at the pinned corpus commit, which declares its own
skip when the corpus is absent.
"""
import json
import os
import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CASES = ROOT / "evals" / "ontology-design"
INDEX = CASES / "index.json"
ROW_KEYS = {"id", "construct", "versions", "brief", "rubric", "citations"}
BRIEF_KEYS = {"id", "versions", "construct"}
BRIEF_SECTIONS = ["Situation", "Constraints", "Question"]
RUBRIC_SECTIONS = ["Correct decision", "Scored points", "Failing choices", "Citations"]
CONSTRUCTS = ("object type", "property", "link type", "action type", "function", "view", "grant")
MAX_BYTES = 4000
ANTI_FILE = "palantir/docs/foundry/ontology/ontology-anti-patterns.md"
# The table of the eight anti-patterns and each pattern's own section, by line, in the file above.
ANTI_TABLE = (19, 28)
ANTI = {
    "System Silos": (30, 76),
    "The Kitchen Sink": (79, 133),
    "Department Silos": (136, 193),
    "The God Object": (196, 263),
    "The Golden Hammer": (266, 357),
    "Action Sprawl": (360, 432),
    "The Time Machine": (435, 497),
    "The Misnomer": (500, 575),
}
CITE = re.compile(r"(?<![A-Za-z0-9_./-])(palantir/docs/foundry/ontology/[A-Za-z0-9_.-]+\.md):([0-9]+)-([0-9]+)(?![0-9])")
POINT = re.compile(r"^- ([0-9]+): \S")
ANTI_NAMED = re.compile(r"Anti-pattern: ([A-Za-z ]+?),")
# The forms ci/check-schema-use.py reads under evals/, and texts no public case may hold.
SCHEMA_USE_FORMS = re.compile(r"(?<![\w-])(?:ap|ont) fn [a-z]|\"(?:action_type|object_type)\"\s*:")
PRIVATE = re.compile(r"act-rq-|/root/|/home/|/var/lib/|academy|\b[0-9a-f]{40}\b|@[a-z0-9.-]+\.[a-z]{2,}", re.I)


def front_matter(text):
    """The front matter as a dict and the body after it; None when the text has no front matter."""
    if not text.startswith("---\n"):
        return None, text
    head, sep, body = text[4:].partition("\n---\n")
    if not sep:
        return None, text
    fields = {}
    for line in head.splitlines():
        key, colon, value = line.partition(": ")
        if not colon or key in fields:
            return None, text
        fields[key] = value
    return fields, body


def sections(body):
    """The sections `## <name>` of a body, in order, each with its text."""
    out = []
    for part in re.split(r"^## ", body, flags=re.M)[1:]:
        name, _, text = part.partition("\n")
        out.append((name.strip(), text.strip()))
    return out


def bullets(text):
    return [line for line in text.splitlines() if line.startswith("- ")]


def normal(text):
    return re.sub(r"\s+", " ", text).strip()


def rows():
    return json.loads(INDEX.read_text(encoding="utf-8"))


def ids():
    return sorted(p.stem for p in (CASES / "briefs").glob("*.md"))


class DesignCases(unittest.TestCase):
    def test_index_lists_every_brief_and_rubric(self):
        # spec: specs/evals/ontology.md#R8
        # spec: specs/evals/ontology.md#R9
        index = rows()
        self.assertIsInstance(index, list)
        self.assertGreaterEqual(len(index), 12)
        listed = [row["id"] for row in index]
        self.assertEqual(len(listed), len(set(listed)))
        self.assertEqual(sorted(listed), ids())
        self.assertEqual(sorted(listed), sorted(p.stem for p in (CASES / "rubrics").glob("*.md")))
        self.assertEqual(sorted(p.name for p in CASES.iterdir()), ["briefs", "index.json", "rubrics"])
        for row in index:
            self.assertEqual(set(row), ROW_KEYS, row.get("id"))
            rid = row["id"]
            self.assertEqual(row["brief"], f"briefs/{rid}.md")
            self.assertEqual(row["rubric"], f"rubrics/{rid}.md")
            fields, _ = front_matter((CASES / row["brief"]).read_text(encoding="utf-8"))
            self.assertIsNotNone(fields, rid)
            self.assertEqual(row["construct"], fields["construct"], rid)
            self.assertEqual(row["versions"], json.loads(fields["versions"]), rid)
            rubric = (CASES / row["rubric"]).read_text(encoding="utf-8")
            ranges = list(dict.fromkeys(m.group(0) for m in CITE.finditer(rubric)))
            self.assertEqual(row["citations"], ranges, rid)
        self.assertGreaterEqual(len({row["construct"] for row in index}), 6)

    def test_a_brief_has_its_form_and_names_no_answer(self):
        # spec: specs/evals/ontology.md#R8
        for rid in ids():
            path = CASES / "briefs" / f"{rid}.md"
            raw = path.read_bytes()
            self.assertLessEqual(len(raw), MAX_BYTES, rid)
            fields, body = front_matter(raw.decode("utf-8"))
            self.assertIsNotNone(fields, rid)
            # No other field: no answer, decision or choice travels with a brief.
            self.assertEqual(set(fields), BRIEF_KEYS, rid)
            self.assertEqual(fields["id"], rid)
            self.assertIn(fields["construct"], CONSTRUCTS, rid)
            versions = json.loads(fields["versions"])
            self.assertIsInstance(versions, list, rid)
            self.assertEqual(len(versions), 2, rid)
            self.assertTrue(all(type(v) is int for v in versions), rid)
            self.assertEqual(versions[0] + 1, versions[1], rid)
            self.assertTrue(29 <= versions[1] <= 36, rid)
            parts = sections(body)
            self.assertEqual([name for name, _ in parts], BRIEF_SECTIONS, rid)
            self.assertTrue(all(text for _, text in parts), rid)
            # The deciding passages belong to the rubric: a brief cites no corpus range and names no anti-pattern.
            self.assertNotIn("palantir/", body, rid)
            self.assertNotIn("Anti-pattern", body, rid)

    def test_a_rubric_has_the_decision_the_failing_choices_and_a_corpus_range(self):
        # spec: specs/evals/ontology.md#R8
        for rid in ids():
            raw = (CASES / "rubrics" / f"{rid}.md").read_bytes()
            self.assertLessEqual(len(raw), MAX_BYTES, rid)
            fields, body = front_matter(raw.decode("utf-8"))
            self.assertIsNotNone(fields, rid)
            self.assertEqual(fields.get("id"), rid)
            parts = dict(sections(body))
            for name in RUBRIC_SECTIONS:
                self.assertTrue(parts.get(name), (rid, name))
            points = bullets(parts["Scored points"])
            self.assertTrue(points, rid)
            matched = [POINT.match(line) for line in points]
            self.assertTrue(all(matched), rid)
            self.assertEqual(sum(int(m.group(1)) for m in matched), 10, rid)
            failing = bullets(parts["Failing choices"])
            self.assertTrue(failing, rid)
            for line in failing:
                named = ANTI_NAMED.findall(line)
                self.assertEqual(len(named), 1, (rid, line))
                self.assertIn(named[0], ANTI, (rid, line))
                cited = [(int(m.group(2)), int(m.group(3))) for m in CITE.finditer(line) if m.group(1) == ANTI_FILE]
                others = [m.group(1) for m in CITE.finditer(line) if m.group(1) != ANTI_FILE]
                self.assertEqual(others, [], (rid, line))
                lo, hi = ANTI[named[0]]
                self.assertTrue(any(a <= hi and b >= lo for a, b in cited), (rid, line))
                self.assertTrue(any(a <= ANTI_TABLE[1] and b >= ANTI_TABLE[0] for a, b in cited), (rid, line))
            for m in CITE.finditer(body):
                self.assertLessEqual(int(m.group(2)), int(m.group(3)), (rid, m.group(0)))
                self.assertGreaterEqual(int(m.group(2)), 1, (rid, m.group(0)))
            self.assertTrue(CITE.search(parts["Citations"]), rid)

    def test_no_sentence_of_a_rubric_is_in_its_brief(self):
        # spec: specs/evals/ontology.md#R8
        for rid in ids():
            brief = normal((CASES / "briefs" / f"{rid}.md").read_text(encoding="utf-8")).lower()
            _, body = front_matter((CASES / "rubrics" / f"{rid}.md").read_text(encoding="utf-8"))
            for line in body.splitlines():
                line = re.sub(r"^(?:## |- (?:[0-9]+: )?)", "", line.strip())
                for sentence in re.split(r"(?<=[.;:!?])\s+", line):
                    sentence = normal(sentence).rstrip(".;:!?").lower()
                    if len(sentence.split()) >= 5:
                        self.assertNotIn(sentence, brief, rid)

    def test_every_citation_resolves_in_the_corpus(self):
        # spec: specs/evals/ontology.md#R8
        # ci/check-citations.py reads every cited file at the commit of ci/corpus-pin.txt; without the corpus it
        # prints nothing, declares its own skip and exits 0.
        r = subprocess.run(
            [sys.executable, "-I", "-B", "ci/check-citations.py", "evals/ontology-design"],
            cwd=str(ROOT), capture_output=True, text=True, env=dict(os.environ),
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertNotIn("citation:", r.stdout)
        if r.stdout.strip():
            # The checker read every range: none is written in a form it passes over.
            ranges = sum(len(CITE.findall(p.read_text(encoding="utf-8"))) for p in CASES.rglob("*.md"))
            files = len(list(CASES.rglob("*.md")))
            self.assertEqual(r.stdout.strip(), f"check-citations: ok ({ranges} citations, {files} files)")

    def test_a_case_holds_no_form_the_schema_use_check_reads_and_no_private_text(self):
        # spec: specs/evals/ontology.md#R8
        files = sorted(p for p in CASES.rglob("*") if p.is_file())
        self.assertGreater(len(files), 0)
        for path in files:
            text = path.read_text(encoding="utf-8")
            rel = path.relative_to(ROOT)
            self.assertIsNone(SCHEMA_USE_FORMS.search(text), rel)
            self.assertIsNone(PRIVATE.search(text), rel)
            self.assertTrue(text.isascii(), rel)


if __name__ == "__main__":
    unittest.main()
