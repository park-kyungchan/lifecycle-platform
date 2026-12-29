"""Check that CAUSES in crates/ap/src/run.rs matches specs/ap/run.md#R93."""
import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


class R93CausesTest(unittest.TestCase):
    # spec: specs/ap/run.md#R93
    def test_r93_causes_table_matches_spec(self):
        spec = (REPO / "specs" / "ap" / "run.md").read_text(encoding="utf-8")
        r93 = next(line for line in spec.splitlines() if line.startswith("- R93:"))
        spec_pairs = []
        for level in ("place", "stage", "launch", "model", "patch", "ours"):
            rest = r93.split(f"`{level}` \u2014 ", 1)[1]
            seg = rest[: min((i for ch in (";", ".") if (i := rest.find(ch)) != -1), default=len(rest))]
            spec_pairs.extend((c, level) for c in re.findall(r"`([a-z0-9_]+)`", seg))
        src = (REPO / "crates" / "ap" / "src" / "run.rs").read_text(encoding="utf-8")
        m = re.search(r"const CAUSES: \[\(&str, &str\); (\d+)\] = \[(.*?)\n\];", src, re.S)
        self.assertIsNotNone(m, "missing CAUSES table in crates/ap/src/run.rs")
        pat = r'\(\s*"([a-z]+)",\s*"([a-z0-9_]+(?: [a-z0-9_]+)*)",?\s*\),?'
        groups = list(re.finditer(pat, m.group(2)))
        self.assertEqual(len(groups), int(m.group(1)))
        self.assertEqual(re.sub(pat, "", m.group(2)).strip(), "")
        table_pairs = [(c, g.group(1)) for g in groups for c in g.group(2).split(" ")]
        self.assertEqual(len({c for c, _ in table_pairs}), len(table_pairs), "duplicate cause code")
        self.assertEqual(table_pairs, spec_pairs)
