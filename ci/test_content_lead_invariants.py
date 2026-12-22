"""Anchored safety-invariant tests for content/skills/lead/{SKILL.md,references/interview.md}.

Reuses ci/check-content.py for the specs/content/lead-skill.md R4 Execution mode check.
Run: python3 -I -B -m unittest discover -s ci -p 'test_content_lead_invariants.py'
"""
from __future__ import annotations

import re
import subprocess
import sys
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
SKILL = ROOT / "content" / "skills" / "lead" / "SKILL.md"
INTERVIEW = ROOT / "content" / "skills" / "lead" / "references" / "interview.md"
CHECK_CONTENT = ROOT / "ci" / "check-content.py"

CANONICAL_FOCUS = (
    "niche_problem",
    "host_lifecycle",
    "edge_failure",
    "ontology_fit",
    "criteria_lock",
    "other",
)


def _sentences(text: str) -> list[str]:
    """Split markdown text into lines/sentences for anchored checks."""
    out: list[str] = []
    for line in text.splitlines():
        for part in re.split(r"(?<=[.!?])\s+", line.strip()):
            if part:
                out.append(part)
    return out


class TestContentLeadInvariants(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.skill_text = SKILL.read_text(encoding="utf-8")
        cls.interview_text = INTERVIEW.read_text(encoding="utf-8")
        cls.skill_sentences = _sentences(cls.skill_text)
        cls.interview_sentences = _sentences(cls.interview_text)

    def test_01_pii_and_credential_ban_with_negation(self) -> None:
        """Invariant 1: interview.md forbids printing/writing credentials or sensitive PII."""
        pat = re.compile(
            r"\bnever\b[^.\n]*\bprint\s+or\s+write\b[^.\n]*\bcredentials\b[^.\n]*\b(?:PII|private data)\b",
            re.I,
        )
        matched = any(pat.search(s) for s in self.interview_sentences)
        self.assertTrue(
            matched,
            "interview.md must contain a negated ban on printing/writing credentials or PII/private data",
        )

    def test_02_self_answer_ban(self) -> None:
        """Invariant 2: interview.md bans self-answering and rejects self-reports as evidence."""
        self.assertIn("never self-answer", self.interview_text)
        self.assertIn("Self-reports are not evidence", self.interview_text)

    def test_03_question_cap_per_message(self) -> None:
        """Invariant 3: <=5 question cap anchored to a question sentence."""
        pat = re.compile(r"<=5\s+(?:questions?|Qs?)\b", re.I)
        self.assertTrue(
            any(pat.search(s) for s in self.interview_sentences),
            "interview.md must anchor '<=5' to questions in the same sentence",
        )

    def test_04_user_words_bind_and_separation(self) -> None:
        """Invariant 4: SKILL.md separates user words from decisions; interview.md requires typed messages."""
        self.assertIn("Separate user words from decisions", self.skill_text)
        self.assertTrue(
            any(
                "typed messages" in s and "confirm" in s
                for s in self.interview_sentences
            ),
            "interview.md must anchor 'typed messages' and 'confirm' in the same sentence",
        )

    def test_05_grant_owner_word_and_delegation_confirm(self) -> None:
        """Invariant 5: SKILL.md keeps grant_owner_word; interview.md anchors delegation + confirm."""
        self.assertIn("grant_owner_word", self.skill_text)
        self.assertTrue(
            any(
                re.search(r"\bdelegation\b", s) and re.search(r"\bconfirm(?:ed)?\b", s)
                for s in self.interview_sentences
            ),
            "interview.md must anchor 'delegation' and 'confirm(ed)' in the same sentence",
        )

    def test_06_anti_theater_question_filter(self) -> None:
        """Invariant 6: interview.md keeps the anti-theater question criterion."""
        self.assertIn("two readings cause different effects", self.interview_text)

    def test_07_check_content_reuses_r4_execution_mode(self) -> None:
        """Invariant 7: reuse ci/check-content.py (includes specs/content/lead-skill.md R4 check)."""
        proc = subprocess.run(
            [sys.executable, "-I", "-B", str(CHECK_CONTENT)],
            cwd=str(ROOT),
            capture_output=True,
            text=True,
            timeout=60,
        )
        self.assertEqual(
            proc.returncode,
            0,
            f"ci/check-content.py failed:\n{proc.stdout}\n{proc.stderr}",
        )
        self.assertIn("0 errors", proc.stdout)

    def test_08_short_reply_and_canonical_focus(self) -> None:
        """Invariant 8: interview.md carries short-reply rule and all 6 canonical focus tokens on one line."""
        self.assertIn("기본대로", self.interview_text)
        self.assertIn("default_taken", self.interview_text)
        focus_line = any(
            all(re.search(rf"\b{tok}\b", line) for tok in CANONICAL_FOCUS)
            for line in self.interview_text.splitlines()
        )
        self.assertTrue(
            focus_line,
            f"interview.md must list all canonical focus tokens on one line: {CANONICAL_FOCUS}",
        )

    def test_09_risk_intake_mapped_to_edge_failure(self) -> None:
        """Invariant 9: interview.md maps all 4 Risk topics to edge_failure on one line."""
        matched = any(
            all(
                tok in line.lower()
                for tok in ("edge_failure", "irreversible", "private data", "external", "login")
            )
            for line in self.interview_text.splitlines()
        )
        self.assertTrue(
            matched,
            "interview.md must map Risk (irreversible, private data, external, login) to edge_failure",
        )

    def test_10_anti_sycophancy_pushback_invariants(self) -> None:
        """Invariant 10 (20.3b): pushback rules sit alongside user authority without dropping guards."""
        agents = (ROOT / "content" / "AGENTS.md").read_text(encoding="utf-8")
        self.assertIn("User words bind", agents)
        self.assertIn("corrections/stops override", agents)
        self.assertIn("Refute flawed premises first (facts; test NO).", agents)
        for rel in ("content/skills/agy-print/SKILL.md", "content/skills/claude-print/SKILL.md"):
            text = (ROOT / rel).read_text(encoding="utf-8")
            self.assertIn("neutral framing, refute/test NO", text, rel)
            self.assertIn("student names", text, rel)
        ext = (ROOT / "content" / "skills" / "forest-keeper" / "references" / "external-gate.md").read_text(encoding="utf-8")
        self.assertIn("The first stage must test the answer NO", ext)
        self.assertIn("The second stage marks a biased framing, or a missing NO answer, as `[Must-Fix]`.", ext)
        self.assertIn("There are at most two external review rounds.", ext)
        self.assertIn("SHA-256 proves only that the files on this host are the ones that were read.", ext)
        self.assertIn("NO (do not build)", self.skill_text)
        self.assertIn("ap check --verify-ready", self.skill_text)
        self.assertIn("exit 75", self.skill_text)
        fk = (ROOT / "content" / "skills" / "forest-keeper" / "SKILL.md").read_text(encoding="utf-8")
        self.assertIn("ap check --verify-ready", fk)
        self.assertIn("exit 75", fk)


if __name__ == "__main__":
    unittest.main()
