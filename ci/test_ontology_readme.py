"""Checks that ontology/README.md keeps only live rules and valid citations."""
from pathlib import Path
import json
import re
import unittest

ROOT = Path(__file__).resolve().parent.parent
README = ROOT / "ontology" / "README.md"

RETIRED_HEADING_RE = re.compile(r"^## Version ([2-9]|1[0-9]|2[0-9])(:|\b)")
REHEARSAL_HEADING_RE = re.compile(r"^### (The migration and the rehearsal|Install.*rehears)")
STALE_MIGRATE_BULLET_RE = re.compile(
    r"HIGHEST = \d+|ont-sql rehearsal: ok|`ontology/migrate` knows version \d+"
)
CITED_HEADING_RE = re.compile(r'ontology/README\.md`?,?\s+"([^"]+)"')
CITED_VERSION_RE = re.compile(r'ontology/README\.md`?,?\s+[Vv]ersion (\d+)\b')
HEADING_RE = re.compile(r"^#{1,6}\s+(.+?)\s*$")


class TestOntologyReadme(unittest.TestCase):
    def setUp(self):
        self.text = README.read_text(encoding="utf-8")
        self.lines = self.text.splitlines()
        self.headings = [m.group(1) for line in self.lines if (m := HEADING_RE.match(line))]

    def test_retired_versions_and_rehearsal_headings_removed(self):
        retired = [line for line in self.lines if RETIRED_HEADING_RE.match(line)]
        rehearsals = [line for line in self.lines if REHEARSAL_HEADING_RE.match(line)]
        self.assertEqual(retired, [], f"retired version headings remain: {retired[:5]}")
        self.assertEqual(rehearsals, [], f"past rehearsal headings remain: {rehearsals[:5]}")

    def test_no_stale_migrate_or_rehearsal_bullets(self):
        stale = [
            f"{lineno}: {line}"
            for lineno, line in enumerate(self.lines, 1)
            if STALE_MIGRATE_BULLET_RE.search(line)
        ]
        self.assertEqual(stale, [], f"stale migrate/rehearsal bullets remain: {stale}")

    def test_each_version_since_65_says_what_it_carries(self):
        """ontology/migrate takes its highest version from the schema, so a forgotten step would pass unseen but for this."""
        source = (ROOT / "ontology" / "migrate").read_text(encoding="utf-8")
        steps = {int(v) for v in re.findall(r"(\d+): step_\d+", source.split("\nSTEPS = {", 1)[1].split("}", 1)[0])}
        self.assertEqual(steps & {10, 45}, {10, 45})
        present = json.loads((ROOT / "ontology" / "work.schema.json").read_text(encoding="utf-8"))["version"]
        for version in range(65, present + 1):
            section = re.search(rf"^## Version {version}:.*?(?=^## |\Z)", self.text, re.M | re.S)
            self.assertIsNotNone(section, f"ontology/README.md has no section for version {version}")
            nothing = f"`ontology/migrate` carries nothing for the pair `{version - 1} {version}`" in section.group(0)
            self.assertNotEqual(nothing, version in steps, f"version {version}: either a step of ontology/migrate or the sentence that it carries nothing")

    def test_head_describes_only_live_source_and_standing_guard(self):
        head_end = next(
            (i for i, line in enumerate(self.lines) if line.startswith("## Version ")),
            len(self.lines),
        )
        head = "\n".join(self.lines[:head_end])
        for phrase in (
            "Declared in version 1:",
            "Links: `packet_task`",
            "Each `markdown_fields` source carries an `exclude` list.",
            "in the lists of `task_states`, `packets` and `reports`",
        ):
            self.assertNotIn(phrase, head)
        for phrase in (
            "`installed_binaries` is the sole source",
            "`installed_artifact`",
            "retired in version 29",
            "Any future glob or `markdown_fields` source",
            "ws-daniel-prayer-login",
            "edu-*",
            "`private`, `custody`, `student`, `oracle`, `secret` or `credential`",
        ):
            self.assertIn(phrase, head)

    def test_live_rules_present_in_head(self):
        head_end = next(
            (i for i, line in enumerate(self.lines) if line.startswith("## Version ")),
            len(self.lines),
        )
        head = "\n".join(self.lines[:head_end])
        for heading in ("The migration", "Live rules and engine limits"):
            self.assertIn(f"## {heading}", head)
        for token in (
            "nonempty_text",
            "<parameter>_empty",
            "qualified: false",
            "unresolved_excluded",
            "subject",
            "record_session",
            "262,144",
            "step_10",
            "step_45",
        ):
            self.assertIn(token, head)

    def test_citations_resolve_to_existing_headings(self):
        targets = [
            ROOT / "AGENTS.md",
            ROOT / "ontology" / "migrate",
            ROOT / "evals" / "README.md",
            ROOT / "crates" / "ap" / "README.md",
            *sorted((ROOT / "specs" / "ap").glob("*.md")),
        ]
        missing = []
        for path in targets:
            for lineno, line in enumerate(path.read_text(encoding="utf-8").splitlines(), 1):
                for m in CITED_HEADING_RE.finditer(line):
                    cited = m.group(1)
                    if cited not in self.headings:
                        missing.append(f"{path.relative_to(ROOT)}:{lineno}: missing heading {cited!r}")
                for m in CITED_VERSION_RE.finditer(line):
                    ver = m.group(1)
                    if not any(h.startswith(f"Version {ver}:") for h in self.headings):
                        missing.append(f"{path.relative_to(ROOT)}:{lineno}: missing Version {ver}")
        self.assertEqual(missing, [], "\n".join(missing))


if __name__ == "__main__":
    unittest.main()
