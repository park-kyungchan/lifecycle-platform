"""Tests that the table of facts in docs/designs/lifecycle.md names only places that exist, and that no
instruction, specification or document sends an agent to a design that this page has ended."""
import json
import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PAGE = "docs/designs/lifecycle.md"
SCHEMA = "ontology/work.schema.json"
HEADER = ["Fact", "Who alone decides it", "Where", "Who reads it", "Not there yet"]
OUTSIDE = {"github:pull_requests"}
ENDED = ("lc-ontology-v2", "design-lifecycle-vnext", "lcv-d15", "round1-structure", "palantir-road")
TEXTS = ("AGENTS.md", "CLAUDE.md", "README.md", "REVIEW.md", "content", "docs", "host", "specs")


def fact_rows(page: str) -> list[list[str]]:
    rows = []
    for line in page.split("\n## 2. ", 1)[1].split("\n## ", 1)[0].splitlines():
        if line.startswith("|"):
            rows.append([cell.strip() for cell in line.strip().strip("|").split("|")])
    if len(rows) < 3 or rows[0] != HEADER:
        raise ValueError("section 2 has no table of facts with the header " + " | ".join(HEADER))
    return rows[2:]


def properties(schema: dict) -> set[str]:
    types = schema["object_types"]
    pairs = types.items() if isinstance(types, dict) else ((t["name"], t) for t in types)
    found = set()
    for name, body in pairs:
        props = body["properties"]
        found.update(f"{name}.{p if isinstance(p, str) else p['name']}" for p in props)
    return found


def place_exists(place: str, repo: Path, known: set[str]) -> bool:
    if place in OUTSIDE or place in known:
        return True
    path, _, member = place.partition("#")
    if "/" not in path or ".." in path.split("/") or not (repo / path).is_file():
        return False
    return not member or member in json.loads((repo / path).read_text(encoding="utf-8"))


def faults(page: str, repo: Path, known: set[str]) -> list[str]:
    out = []
    for row in fact_rows(page):
        if len(row) != len(HEADER) or not row[0] or not row[1] or not row[3]:
            out.append(f"{row[0]}: a fact, its decider and its reader must be named")
            continue
        places = re.findall(r"`([^`]+)`", row[2])
        if re.sub(r"`[^`]+`|[\s,]", "", row[2]):
            out.append(f"{row[0]}: a place stands in backticks, and nothing else in its cell")
        if not places and not row[4]:
            out.append(f"{row[0]}: names no place and does not say what is not there yet")
        out += [f"{row[0]}: no such place: {p}" for p in places if not place_exists(p, repo, known)]
    return out


class DesignPage(unittest.TestCase):
    def setUp(self) -> None:
        self.page = (REPO / PAGE).read_text(encoding="utf-8")
        self.known = properties(json.loads((REPO / SCHEMA).read_text(encoding="utf-8")))

    def test_every_place_in_the_table_exists(self) -> None:
        self.assertEqual(faults(self.page, REPO, self.known), [])

    def test_a_place_that_does_not_exist_is_found(self) -> None:
        for real, planted in (("request.words", "request.wishes"), ("review.verdict", "opinion.verdict"),
                              ("ci/gate-files.json", "ci/gone.json"), ("policy.json#hosts", "policy.json#hands"),
                              ("github:pull_requests", "github:wishes")):
            with self.subTest(planted=planted):
                self.assertIn(f"`{real}`" if "#" not in real else real, self.page)
                found = faults(self.page.replace(real, planted), REPO, self.known)
                self.assertTrue(any(planted in f for f in found), found)

    def test_a_row_without_decider_or_place_is_found(self) -> None:
        row = "| A new fact | | `request.words` | the Lead | |"
        bare = "| A new fact | the Lead | | the Lead | |"
        prose = "| A new fact | the Lead | somewhere | the Lead | soon (3) |"
        mark = "| --- | --- | --- | --- | --- |"
        for planted in (row, bare, prose):
            self.assertEqual(len(faults(self.page.replace(mark, mark + "\n" + planted), REPO, self.known)), 1)

    def test_agents_are_sent_to_the_page_and_to_no_ended_design(self) -> None:
        self.assertIn(PAGE, (REPO / "AGENTS.md").read_text(encoding="utf-8"))
        ended = self.page.split("\n## 5. ", 1)[1].split("\n## ", 1)[0]
        for name in ENDED:
            self.assertIn(name, ended)
        sent = []
        for top in TEXTS:
            base = REPO / top
            paths = [base] if base.is_file() else sorted(base.rglob("*.md"))
            self.assertTrue(paths, f"{top} is gone or holds no text: name what took its place")
            for path in paths:
                if path.relative_to(REPO).as_posix() != PAGE:
                    text = path.read_text(encoding="utf-8")
                    sent += [f"{path.relative_to(REPO)}: {name}" for name in ENDED if name in text]
        self.assertEqual(sent, [])


if __name__ == "__main__":
    unittest.main()
