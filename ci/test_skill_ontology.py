"""Tests of the skill ontology-engineering: its decision tables, anti-patterns, answer line and its distance from the
rubrics of evals/ontology-design (no text of a rubric may enter the skill).
Run: python3 -I -B -m unittest discover -s ci -p 'test_skill_ontology.py'
"""
import json
import re
import subprocess
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SKILL = REPO / "content" / "skills" / "ontology-engineering"
TABLES = SKILL / "references" / "decision-tables.md"
ANTI = SKILL / "references" / "anti-patterns.md"
FORM = SKILL / "references" / "proposal-form.md"
MAP = SKILL / "references" / "engine-map.md"
RUBRICS = REPO / "evals" / "ontology-design" / "rubrics"
SPECS = REPO / "engine" / "specs" / "ont"

HEADINGS = [
    "Entity or event",
    "Links",
    "Who applies an action",
    "Criteria that hold an invariant",
]
RANGE = re.compile(r"palantir/docs/foundry/[A-Za-z0-9_./-]+\.md:(\d+)-(\d+)")
CLAUSE = re.compile(r"engine/specs/ont/([a-z0-9-]+\.md)#R(\d+)")
ANSWER = re.compile(
    r"^ANSWER construct=<[^>]+>; name=<[^>]+>; cite=palantir/<path>\.md:<a>-<b>; engine=<clause>$"
)
PATTERNS = {
    "System Silos": (30, 76),
    "Kitchen Sink": (79, 133),
    "Department Silos": (136, 193),
    "God Object": (196, 263),
    "Golden Hammer": (266, 357),
    "Action Sprawl": (360, 432),
    "Time Machine": (435, 497),
    "Misnomer": (500, 575),
}


def tables():
    """The four tables: {heading: [row text, ...]} in file order."""
    out, cur = {}, None
    for line in TABLES.read_text().splitlines():
        if line.startswith("## "):
            cur = line[3:].strip()
            out[cur] = []
        elif cur and line.startswith("|") and not re.match(r"^\|[\s|:-]+$", line):
            out[cur].append(line)
    for k in out:
        out[k] = out[k][1:]  # the header row
    return out


def clauses(text):
    return {w for w in re.split(r"[.;:!?\n,]", text) if len(w.split()) >= 5}


def norm(s):
    return " ".join(s.lower().split())


class Files(unittest.TestCase):
    def test_files_exist(self):
        for p in (TABLES, ANTI, FORM, MAP, SKILL / "SKILL.md"):
            self.assertTrue(p.is_file(), p)

    def test_map_lists_the_new_files(self):
        data = json.loads((REPO / "map.json").read_text())
        listed = {p for c in data["components"] for p in c["paths"]}
        for p in (TABLES, ANTI, Path(__file__)):
            self.assertIn(str(p.relative_to(REPO)), listed)

    def test_skill_triggers_on_a_recurring_decision(self):
        text = (SKILL / "SKILL.md").read_text()
        front = text.split("---")[1]
        self.assertIn("recurring decision", front)
        for ref in ("decision-tables.md", "anti-patterns.md", "proposal-form.md"):
            self.assertIn(ref, text)


class DecisionTables(unittest.TestCase):
    def test_four_headings_come_first_in_order(self):
        heads = [l[3:].strip() for l in TABLES.read_text().splitlines() if l.startswith("## ")]
        self.assertEqual(heads[:4], HEADINGS)
        self.assertTrue(TABLES.read_text().startswith("## Entity or event"))

    def test_every_row_has_a_corpus_range_and_an_engine_clause(self):
        t = tables()
        for h in HEADINGS:
            self.assertGreaterEqual(len(t[h]), 4, h)
            for row in t[h]:
                m = RANGE.search(row)
                self.assertTrue(m, row)
                self.assertLessEqual(int(m.group(1)), int(m.group(2)), row)
                c = CLAUSE.search(row)
                self.assertTrue(c, row)
                spec = (SPECS / c.group(1)).read_text()
                self.assertRegex(spec, r"(?m)^- R%s\b" % c.group(2), row)

    def test_the_misses_of_the_cut_briefs_are_encoded(self):
        t = tables()
        low = {h: norm(" ".join(t[h])) for h in HEADINGS}
        self.assertIn("status", low["Entity or event"])
        self.assertIn("$now", low["Entity or event"])
        self.assertIn("every object it names", low["Links"])
        self.assertIn("creating and withdrawing stay with the lead", low["Who applies an action"])
        self.assertIn("supersede", low["Criteria that hold an invariant"])
        self.assertIn("one active attempt", low["Criteria that hold an invariant"])
        self.assertIn("shared object", low["Criteria that hold an invariant"])


class AntiPatterns(unittest.TestCase):
    def test_eight_patterns_each_inside_its_section(self):
        text = ANTI.read_text()
        for name, (a, b) in PATTERNS.items():
            rows = [l for l in text.splitlines() if l.startswith("| " + name)]
            self.assertEqual(len(rows), 1, name)
            m = re.search(r"ontology-anti-patterns\.md:(\d+)-(\d+)", rows[0])
            self.assertTrue(m, name)
            self.assertTrue(a <= int(m.group(1)) <= int(m.group(2)) <= b, name)
        self.assertIn("ontology-anti-patterns.md:19-28", text)


class AnswerLine(unittest.TestCase):
    def test_the_form_ends_with_the_answer_line(self):
        last = [l for l in FORM.read_text().splitlines() if l.strip()][-1]
        self.assertRegex(last, ANSWER)


class Rubrics(unittest.TestCase):
    def test_no_clause_of_a_rubric_is_in_the_skill(self):
        skill = norm(" ".join(p.read_text() for p in SKILL.rglob("*.md")))
        seen = 0
        for rub in sorted(RUBRICS.glob("*.md")):
            for c in clauses(rub.read_text()):
                seen += 1
                n = norm(c)
                if n.startswith(("id ", "brief ")):
                    continue
                self.assertNotIn(n, skill, f"{rub.name}: {c.strip()}")
        self.assertGreater(seen, 100)


class Corpus(unittest.TestCase):
    def test_ranges_resolve_at_the_pin(self):
        corpus = Path("/root/workspace/external/reference-docs")
        if not corpus.is_dir():
            self.skipTest("corpus absent")
        r = subprocess.run(
            ["python3", "-I", "-B", str(REPO / "ci" / "check-citations.py"), str(SKILL)],
            capture_output=True, text=True, cwd=REPO,
        )
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)


if __name__ == "__main__":
    unittest.main()
