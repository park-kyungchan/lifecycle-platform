"""Tests of the skill ontology-engineering: its decision tables, anti-patterns and its distance from the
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
        for p in (TABLES, SKILL / "SKILL.md"):
            self.assertTrue(p.is_file(), p)

    def test_map_covers_the_skill_and_its_test_by_directory(self):
        data = json.loads((REPO / "map.json").read_text())
        listed = [p for c in data["components"] for p in c["paths"]]
        for p in (TABLES, Path(__file__)):
            rel = str(p.relative_to(REPO))
            self.assertTrue(any(entry.endswith("/") and rel.startswith(entry) for entry in listed), rel)

    def test_skill_triggers_on_a_recurring_decision(self):
        text = (SKILL / "SKILL.md").read_text()
        front = text.split("---")[1]
        self.assertIn("recurring decision", front)
        self.assertIn("decision-tables.md", text)

    def test_skill_names_the_trial_on_a_copy_of_the_live_data(self):
        self.assertIn("ontology/try", (SKILL / "SKILL.md").read_text())


class DecisionTables(unittest.TestCase):
    def test_four_headings_come_first_in_order(self):
        heads = [l[3:].strip() for l in TABLES.read_text().splitlines() if l.startswith("## ")]
        self.assertEqual(heads[:4], HEADINGS)
        self.assertTrue(TABLES.read_text().startswith("## Entity or event"))

    def test_every_row_has_a_valid_source_and_engine_clause(self):
        t = tables()
        for h in HEADINGS + ["Stored, derived or read"]:
            if h in HEADINGS:
                self.assertGreaterEqual(len(t[h]), 4, h)
            for row in t[h]:
                cols = [c.strip() for c in row.strip().strip("|").split("|")]
                self.assertEqual(len(cols), 4, row)
                corpus_col, engine_col = cols[2], cols[3]
                m = RANGE.search(corpus_col)
                if m:
                    self.assertLessEqual(int(m.group(1)), int(m.group(2)), row)
                else:
                    self.assertIn(corpus_col, ("engine clause", "host decision"), row)
                if corpus_col == "engine clause":
                    self.assertNotEqual(engine_col, "none", row)
                if engine_col == "none":
                    continue
                clauses_found = CLAUSE.findall(engine_col)
                self.assertTrue(clauses_found, row)
                for spec_file, num in clauses_found:
                    spec = (SPECS / spec_file).read_text()
                    self.assertRegex(spec, r"(?m)^- R%s\b" % num, row)
        for row in t["Where the engine differs from Palantir"]:
            cols = [c.strip() for c in row.strip().strip("|").split("|")]
            engine_col = cols[2]
            if engine_col == "none":
                continue
            clauses_found = CLAUSE.findall(engine_col)
            self.assertTrue(clauses_found, row)
            for spec_file, num in clauses_found:
                spec = (SPECS / spec_file).read_text()
                self.assertRegex(spec, r"(?m)^- R%s\b" % num, row)

    def test_repaired_citations_and_rules(self):
        skill_text = (SKILL / "SKILL.md").read_text()
        tables_text = TABLES.read_text()
        self.assertIn("ontology-system.md:25-35", skill_text)
        self.assertNotIn("ontology-system.md:13", skill_text)
        self.assertIn("ontology-best-practices.md:39-47,288-293", skill_text)
        self.assertNotIn("the first row that fits decides", skill_text)
        for bad in (
            "ontology-anti-patterns.md:53-60",
            "ontology-best-practices.md:157-162",
            "ontology-structural-guidance.md:343-358",
            "ontology-design-validation.md:102-118",
            "submission-criteria.md:15-17",
            "schema-plan.md#R1",
            "schema-language.md#R31",
            "action-types/rules.md:39-44",
            "ontology-anti-patterns.md:425-431",
            "construct:",
        ):
            self.assertNotIn(bad, tables_text)
        ent = {
            row.split("|")[1].strip(): [c.strip() for c in row.strip().strip("|").split("|")]
            for row in tables()["Entity or event"]
        }
        self.assertEqual(ent["Event needs duration and end state"][2], "host decision")
        self.assertEqual(ent["Event needs duration and end state"][3], "engine/specs/ont/action.md#R52")
        self.assertEqual(ent["No identity/links, read only with owner"][3], "none")
        crit_rows = {
            row.split("|")[1].strip(): [c.strip() for c in row.strip().strip("|").split("|")]
            for row in tables()["Criteria that hold an invariant"]
        }
        use_once = crit_rows["Use once"]
        self.assertEqual(use_once[2], "engine clause")
        self.assertNotIn("exempt", norm(use_once[1]))
        self.assertNotIn("actor", norm(use_once[1]))
        for clause in (
            "action.md#r4",
            "action.md#r5",
            "action.md#r6",
            "action.md#r65",
            "action.md#r71",
            "action.md#r72",
            "action.md#r108",
        ):
            self.assertIn(clause, norm(use_once[3]))
        self.assertIn("invalid_parameter", norm(use_once[1]))
        self.assertIn("present", norm(use_once[1]))
        self.assertIn("create_object", norm(use_once[1]))
        self.assertIn("immediate", norm(use_once[1]))
        cap_row = crit_rows["Cap or invariant across objects"]
        for clause in ("fn.md#r35", "fn.md#r38", "fn.md#r40", "action-sql.md#r22"):
            self.assertIn(clause, norm(cap_row[3]))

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
        text = TABLES.read_text()
        for name, (a, b) in PATTERNS.items():
            rows = [l for l in text.splitlines() if l.startswith("| " + name)]
            self.assertEqual(len(rows), 1, name)
            m = re.search(r"ontology-anti-patterns\.md:(\d+)-(\d+)", rows[0])
            self.assertTrue(m, name)
            self.assertTrue(a <= int(m.group(1)) <= int(m.group(2)) <= b, name)
        self.assertIn("ontology-anti-patterns.md:19-28", text)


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
