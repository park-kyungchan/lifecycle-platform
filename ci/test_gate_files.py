"""Tests that ci/gate-files.json stays valid, non-empty, and complete (specs/ap/ci.md R19)."""
import json
import posixpath
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
GATE_LIST_PATH = "ci/gate-files.json"
GATE_TEST_PATH = "ci/test_gate_files.py"
POLICY_PATH = "host/etc/agent-platform/policy.json"

# Tracked paths named in .github/workflows/**, check, or a script they follow that are
# deliberately left out of ci/gate-files.json (targets under test, docs, or unguarded specs).
LEFT_OUT_ON_PURPOSE = {
    "CLAUDE.md": "subject doc read/named by ci/check-content.py and ci/host-run-scope.sh, not a check",
    "README.md": "subject doc named by ci/check-content.py, ci/check-host.py, and shell tests, not a check",
    "content/runtime-references/ONTOLOGY-USE.md": "generated reference doc scanned by ci/check-schema-use.py",
    "crates/ap/README.md": "subject doc whose headings ci/check-content.py checks, not a check",
    "scripts/ap-academy-backup": "production script under test by scripts/test-backup-store.sh, not a check",
    "scripts/ap-adhoc-run": "production script under test by scripts/test-ap-adhoc-run.py, not a check",
    "scripts/ap-archive": "production script under test by scripts/test-ap-archive.sh, not a check",
    "scripts/ap-disk-archive-hook": "production script under test by scripts/test-ap-archive.sh, not a check",
    "scripts/ap-pg": "production script under test by scripts/test-backup-store.sh, not a check",
    "scripts/backup-store.sh": "production script under test by scripts/test-backup-store.sh, not a check",
    "scripts/pc-pull.sh": "production script under test by scripts/test-pc-pull.sh, not a check",
    "specs/ap/ci.md": "spec doc cited in ci/check-spec-trace.py comments, not in units.approval.guarded",
    "specs/content/agents-file.md": "spec doc cited in ci/check-content.py comments, not a check",
}

# Hand-listed gate patterns in lifecycle-platform (absent .gitattributes is omitted).
HAND_PATTERNS = (
    "host/**",
    "crates/ap/src/**",
    "content/skills/lead/scripts/**",
    "REVIEW.md",
    "Cargo.toml",
    ".cargo/**",
    "clippy.toml",
    "rust-toolchain.toml",
)

TOKEN_RE = re.compile(r"[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.*-]+)*")


def is_exact_path(path):
    """Match exact_path() in crates/ap/src/review.rs (R13)."""
    if not path:
        return False
    parts = path.split("/")
    for part in parts:
        if not part or part in (".", ".."):
            return False
        if any(ch in part for ch in "*?["):
            return False
    return True


def is_valid_pattern(pattern):
    """Match write_set_pattern() in crates/ap/src/review.rs (R13)."""
    if not isinstance(pattern, str):
        return False
    raw = pattern.encode("utf-8")
    if not (1 <= len(raw) <= 200):
        return False
    if any(ord(ch) < 0x20 or ord(ch) == 0x7F for ch in pattern):
        return False
    if pattern.endswith("/**"):
        return is_exact_path(pattern[:-3])
    return is_exact_path(pattern)


def matches_pattern(pattern, rel_path):
    """Match raw_matches_pattern() in crates/ap/src/review/gate.rs."""
    if pattern.endswith("/**"):
        prefix = pattern[:-2]  # "<dir>/"
        return rel_path.startswith(prefix) and len(rel_path) > len(prefix)
    return rel_path == pattern


def pattern_covers(outer, inner):
    """True when every path matched by `inner` is also matched by `outer`."""
    if outer == inner:
        return True
    if outer.endswith("/**"):
        outer_prefix = outer[:-2]
        if inner.endswith("/**"):
            return inner[:-2].startswith(outer_prefix)
        return inner.startswith(outer_prefix) and len(inner) > len(outer_prefix)
    return False


def tracked_files(repo_root):
    out = subprocess.run(
        ["git", "-C", str(repo_root), "-c", "core.quotePath=false", "ls-files", "-z"],
        check=True,
        capture_output=True,
    ).stdout
    return sorted(p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p)


def is_followable_script(rel_path):
    if rel_path == "check" or rel_path.startswith(".github/workflows/"):
        return True
    if rel_path.endswith((".sh", ".py")):
        name = posixpath.basename(rel_path)
        if rel_path.startswith(("ci/test_", "tests/test_")) or name == "test_apply.py":
            return False
        return True
    return False


def collect_referenced_paths(repo_root, tracked, left_out=LEFT_OUT_ON_PURPOSE):
    """Collect tracked repo paths started, sourced, or read from .github/workflows/** and check."""
    tracked_set = set(tracked)
    seeds = sorted(p for p in tracked if p.startswith(".github/workflows/"))
    if "check" in tracked_set:
        seeds.append("check")

    queue = list(seeds)
    visited = set(seeds)
    refs = {}  # target -> set of referencing files

    def record(target, source):
        refs.setdefault(target, set()).add(source)
        if target in left_out or target in visited:
            return
        if is_followable_script(target):
            visited.add(target)
            queue.append(target)

    # Expand unittest discover loops in check.
    if "check" in tracked_set:
        check_text = (repo_root / "check").read_text(encoding="utf-8", errors="replace")
        if re.search(r"unittest\s+discover\s+-s\s+github\s+-p\s+'test_\*\.py'", check_text):
            for p in tracked:
                if p.startswith("github/test_") and p.endswith(".py"):
                    record(p, "check")
        if re.search(r"unittest\s+discover\s+-s\s+tests\s+-p\s+", check_text):
            for p in tracked:
                if p.startswith("tests/test_") and p.endswith(".py"):
                    record(p, "check")
        if re.search(r"unittest\s+discover\s+-s\s+ci\s+-p\s+", check_text):
            for p in tracked:
                if p.startswith("ci/test_") and p.endswith(".py"):
                    record(p, "check")

    while queue:
        cur = queue.pop(0)
        full = repo_root / cur
        if not full.is_file():
            continue
        text = full.read_text(encoding="utf-8", errors="replace")
        cur_dir = posixpath.dirname(cur)
        for line in text.splitlines():
            stripped = line.strip()
            if not stripped or stripped.startswith("#"):
                continue
            for m in TOKEN_RE.finditer(stripped):
                tok = m.group(0).strip(".,;:'\"()[]{}")
                if not tok:
                    continue
                cand = None
                if tok in tracked_set and ("/" in tok or len(tok) > 3):
                    cand = tok
                elif cur_dir:
                    joined = posixpath.normpath(f"{cur_dir}/{tok}")
                    if joined in tracked_set:
                        cand = joined
                if cand is None and cur == "check":
                    eng = posixpath.normpath(f"engine/{tok}")
                    if eng in tracked_set:
                        cand = eng
                if cand is not None:
                    record(cand, cur)
    return refs


def validate_gate_files(repo_root, tracked, gate_data, guarded_patterns, left_out=LEFT_OUT_ON_PURPOSE, require_self=True):
    """Return a list of error strings for ci/gate-files.json against repo_root."""
    errors = []
    if not isinstance(gate_data, dict) or set(gate_data.keys()) != {"paths"}:
        return ["ci/gate-files.json must be a JSON object with only the key 'paths'"]
    patterns = gate_data["paths"]
    if not isinstance(patterns, list) or not patterns:
        return ["ci/gate-files.json 'paths' must be a non-empty array"]

    valid_patterns = []
    for pat in patterns:
        if not is_valid_pattern(pat):
            errors.append(f"invalid pattern: {pat!r}")
        else:
            valid_patterns.append(pat)

    if require_self:
        for required in (GATE_LIST_PATH, GATE_TEST_PATH):
            if required not in valid_patterns:
                errors.append(f"ci/gate-files.json must name {required}")

    for pat in valid_patterns:
        if not any(matches_pattern(pat, t) for t in tracked):
            errors.append(f"pattern matches no tracked file: {pat}")

    refs = collect_referenced_paths(repo_root, tracked, left_out=left_out)
    for target in sorted(refs):
        if target in left_out:
            continue
        if not any(matches_pattern(pat, target) for pat in valid_patterns):
            srcs = ", ".join(sorted(refs[target]))
            errors.append(f"referenced path not covered by any pattern: {target} (from {srcs})")

    for gpat in guarded_patterns:
        if not any(matches_pattern(gpat, t) for t in tracked):
            # Paths of other repositories (e.g. A) or retired paths match nothing in L.
            continue
        if not any(pattern_covers(pat, gpat) for pat in valid_patterns):
            errors.append(f"guarded policy pattern missing from ci/gate-files.json: {gpat}")

    return errors


def load_policy_guarded(repo_root):
    data = json.loads((repo_root / POLICY_PATH).read_text(encoding="utf-8"))
    return data["units"]["approval"]["guarded"]


class GateFilesListTest(unittest.TestCase):
    """ci/gate-files.json matches gate.rs grammar and stays complete (specs/ap/ci.md R19)."""

    # spec: specs/ap/ci.md#R19
    def test_gate_files_list_is_valid_and_whole(self):
        tracked = tracked_files(REPO)
        gate_data = json.loads((REPO / GATE_LIST_PATH).read_text(encoding="utf-8"))
        guarded = load_policy_guarded(REPO)
        errors = validate_gate_files(REPO, tracked, gate_data, guarded)
        self.assertEqual(errors, [], "\n".join(errors))

        # Verify hand-listed patterns present in this repository are covered.
        for pat in HAND_PATTERNS:
            if any(matches_pattern(pat, t) for t in tracked):
                self.assertTrue(
                    any(pattern_covers(gp, pat) for gp in gate_data["paths"]),
                    f"hand-listed pattern missing: {pat}",
                )

        # Every excluded entry must still exist as a tracked file with a non-empty reason.
        tracked_set = set(tracked)
        for path, reason in LEFT_OUT_ON_PURPOSE.items():
            self.assertIn(path, tracked_set, f"stale LEFT_OUT_ON_PURPOSE entry: {path}")
            self.assertTrue(isinstance(reason, str) and reason.strip(), f"empty reason for {path}")

    # spec: specs/ap/ci.md#R19
    def test_rejects_pattern_without_tracked_file(self):
        # Fails before: no test checked that every pattern in ci/gate-files.json matches a tracked file.
        tracked = [GATE_LIST_PATH, GATE_TEST_PATH, "check", ".github/workflows/rust.yml"]
        gate_data = {
            "paths": [GATE_LIST_PATH, GATE_TEST_PATH, "check", ".github/**", "missing/gone.sh"],
        }
        with tempfile.TemporaryDirectory(prefix="gate-files-empty.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / ".github" / "workflows" / "rust.yml").write_text("name: CI\n", encoding="utf-8")
            (root / "check").write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
            errors = validate_gate_files(root, tracked, gate_data, [], left_out={})
        self.assertTrue(any("matches no tracked file: missing/gone.sh" in e for e in errors), errors)

    # spec: specs/ap/ci.md#R19
    def test_rejects_script_named_by_check_that_stands_in_no_pattern(self):
        # Fails before: no test followed scripts named by check/.github/workflows/** against ci/gate-files.json.
        with tempfile.TemporaryDirectory(prefix="gate-files-trial.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / "ci").mkdir()
            (root / "scripts").mkdir()
            (root / ".github" / "workflows" / "rust.yml").write_text("name: CI\nrun: ./check\n", encoding="utf-8")
            (root / "check").write_text("#!/bin/sh\nbash scripts/uncovered.sh\n", encoding="utf-8")
            (root / "scripts" / "uncovered.sh").write_text("#!/bin/sh\necho hi\n", encoding="utf-8")
            (root / GATE_LIST_PATH).write_text("{}", encoding="utf-8")
            (root / GATE_TEST_PATH).write_text("", encoding="utf-8")
            tracked = [
                ".github/workflows/rust.yml",
                "check",
                GATE_LIST_PATH,
                GATE_TEST_PATH,
                "scripts/uncovered.sh",
            ]
            gate_data = {"paths": [".github/**", "check", GATE_LIST_PATH, GATE_TEST_PATH]}
            errors = validate_gate_files(root, tracked, gate_data, [], left_out={})
            self.assertTrue(
                any("scripts/uncovered.sh" in e and "not covered" in e for e in errors),
                errors,
            )

            # Follow transitively through a covered script to an uncovered helper.
            (root / "scripts" / "helper.sh").write_text("#!/bin/sh\necho helper\n", encoding="utf-8")
            (root / "scripts" / "uncovered.sh").write_text("#!/bin/sh\nbash scripts/helper.sh\n", encoding="utf-8")
            tracked.append("scripts/helper.sh")
            gate_data["paths"].append("scripts/uncovered.sh")
            errors2 = validate_gate_files(root, tracked, gate_data, [], left_out={})
            self.assertTrue(
                any("scripts/helper.sh" in e and "not covered" in e for e in errors2),
                errors2,
            )

    # spec: specs/ap/ci.md#R19
    def test_rejects_missing_guarded_policy_pattern_and_ignores_absent_other_repo_paths(self):
        # Fails before: no test checked that L-matching units.approval.guarded patterns stand in ci/gate-files.json.
        with tempfile.TemporaryDirectory(prefix="gate-files-guarded.") as td:
            root = Path(td)
            (root / ".github" / "workflows").mkdir(parents=True)
            (root / ".github" / "workflows" / "rust.yml").write_text("name: CI\n", encoding="utf-8")
            (root / "check").write_text("#!/bin/sh\necho ok\n", encoding="utf-8")
            tracked = [
                ".github/workflows/rust.yml",
                "check",
                GATE_LIST_PATH,
                GATE_TEST_PATH,
                "scripts/guarded.sh",
            ]
            gate_data = {"paths": [".github/**", "check", GATE_LIST_PATH, GATE_TEST_PATH]}
            guarded = [
                "scripts/guarded.sh",
                "apps/academy/dc-gang-a/src/lms/examPaperWrite.ts",
            ]
            errors = validate_gate_files(root, tracked, gate_data, guarded, left_out={})
            self.assertTrue(any("guarded policy pattern missing" in e and "scripts/guarded.sh" in e for e in errors), errors)
            self.assertFalse(any("examPaperWrite.ts" in e for e in errors), errors)

            # Adding scripts/guarded.sh satisfies the check while A's absent path stays ignored.
            gate_data["paths"].append("scripts/guarded.sh")
            self.assertEqual(validate_gate_files(root, tracked, gate_data, guarded, left_out={}), [])


if __name__ == "__main__":
    unittest.main()
