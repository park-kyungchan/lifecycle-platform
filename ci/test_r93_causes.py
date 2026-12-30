"""Check that CAUSES in crates/ap/src/run.rs matches specs/ap/run.md#R93."""
import re
import unittest
from collections import Counter
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
ALLOWED_TWICE = {}  # code: short reason
CAUSE_RE = re.compile(r'cause!\(\s*"([a-z0-9_]+)"\s*\)')


def check_uses(run_src, pc_src, table_pairs):
    body, sep, _ = run_src.partition("\n#[cfg(test)]\nmod tests {")
    assert sep, "missing mod tests marker in crates/ap/src/run.rs"
    levels, pc_uses = dict(table_pairs), CAUSE_RE.findall(pc_src)
    counts = Counter(CAUSE_RE.findall(body) + pc_uses)
    dups = {c: n for c, n in counts.items() if n > (2 if c in ALLOWED_TWICE else 1)}
    unused = sorted(c for c, lvl in table_pairs if lvl not in ("place", "patch") and not counts[c])
    bad_pc = [c for c in pc_uses if levels.get(c) != "stage"]
    assert not (dups or unused or bad_pc), f"dups={dups} unused={unused} bad_pc={bad_pc}"


class R93CausesTest(unittest.TestCase):
    # spec: specs/ap/run.md#R93
    def test_r93_causes_table_matches_spec(self):
        spec = (REPO / "specs" / "ap" / "run.md").read_text(encoding="utf-8")
        r93 = " ".join(re.search(r"^- R93:.*(?:\n  .*)*", spec, re.M).group(0).split())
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
        check_uses(src, (REPO / "crates" / "ap" / "src" / "run" / "pc.rs").read_text(encoding="utf-8"), table_pairs)
