"""Closed-world static antipattern invariant: Rules A & B ONLY (Wave 20 Bug #6 / Wave 21 PR-1b, S8).

- Rule A: Scans ONLY `crates/ap/tests/**/*.rs` (explicitly excluding `crates/ap/src/**`).
  Flags `.exists()`, `.try_exists()`, and `metadata(` (excluding `symlink_metadata(`) on lines
  referencing `sock` or `socket` unless allowed via `// antipattern-allow: <reason>` or pinned
  in `KNOWN_RULE_A_EXCEPTIONS`.
- Rule B (S8): Scans whole files `crates/ap/src/door.rs` AND `crates/ap/src/door/**/*.rs`.
  Forbids `fs::rename(` / `std::fs::rename(` unless allowed via `// antipattern-allow: <reason>`
  or pinned in `KNOWN_RULE_B_EXCEPTIONS`.
- NO Rule C: `"origin/main"` grep-lint is intentionally omitted (superseded by One Checkout).
"""
from __future__ import annotations

import re
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

ALLOW_RE = re.compile(r"//\s*antipattern-allow:\s*\S+")
RULE_A_SOCK_RE = re.compile(r"\b(?:sock|socket)\b", re.IGNORECASE)
RULE_A_CALL_RE = re.compile(r"(?:\.exists\s*\(|\.try_exists\s*\(|(?<![A-Za-z0-9_])metadata\s*\()")
RULE_B_RENAME_RE = re.compile(r"\b(?:std::)?fs::rename\s*\(")

# Exact pinned pre-existing baseline exceptions preserved under PR-1b's zero-Rust boundary.
# Any extra occurrence (even in the same file) or changed snippet fails closed immediately.
KNOWN_RULE_A_EXCEPTIONS: dict[tuple[str, str], str] = {
    (
        "crates/ap/tests/door_service.rs",
        "if self.sock.exists() {",
    ): "pre-existing daemon readiness poll in start_daemon(); remove or tag in follow-up Rust PR",
}
KNOWN_RULE_B_EXCEPTIONS: dict[tuple[str, str], str] = {
    (
        "crates/ap/src/door/service.rs",
        "if let Err(e) = fs::rename(&tmp, &target) {",
    ): "atomic JSON CAPS_FILE write in save_caps_map(), not a socket rename; tag in follow-up Rust PR",
}


def _is_allowed_line(lines: list[str], idx: int) -> bool:
    if ALLOW_RE.search(lines[idx]):
        return True
    if idx > 0 and ALLOW_RE.search(lines[idx - 1]):
        return True
    return False


def scan_rule_a(
    repo_root: Path,
    known_exceptions: dict[tuple[str, str], str] = KNOWN_RULE_A_EXCEPTIONS,
) -> list[str]:
    tests_dir = repo_root / "crates/ap/tests"
    if not tests_dir.is_dir():
        return []
    violations: list[str] = []
    seen_exceptions: dict[tuple[str, str], int] = {}
    for path in sorted(tests_dir.rglob("*.rs")):
        rel = path.relative_to(repo_root).as_posix()
        lines = path.read_text(encoding="utf-8").splitlines()
        for idx, line in enumerate(lines):
            if line.lstrip().startswith("//"):
                continue
            if RULE_A_SOCK_RE.search(line) and RULE_A_CALL_RE.search(line):
                if _is_allowed_line(lines, idx):
                    continue
                key = (rel, line.strip())
                if key in known_exceptions:
                    seen_exceptions[key] = seen_exceptions.get(key, 0) + 1
                    if seen_exceptions[key] > 1:
                        violations.append(
                            f"rule_a@{rel}:{idx + 1}: duplicate occurrence of allowlisted line: {line.strip()}"
                        )
                    continue
                violations.append(f"rule_a@{rel}:{idx + 1}: {line.strip()}")
    return violations


def scan_rule_b(
    repo_root: Path,
    known_exceptions: dict[tuple[str, str], str] = KNOWN_RULE_B_EXCEPTIONS,
) -> list[str]:
    targets: list[Path] = []
    door_rs = repo_root / "crates/ap/src/door.rs"
    if door_rs.is_file():
        targets.append(door_rs)
    door_dir = repo_root / "crates/ap/src/door"
    if door_dir.is_dir():
        targets.extend(sorted(door_dir.rglob("*.rs")))

    violations: list[str] = []
    seen_exceptions: dict[tuple[str, str], int] = {}
    for path in targets:
        rel = path.relative_to(repo_root).as_posix()
        lines = path.read_text(encoding="utf-8").splitlines()
        for idx, line in enumerate(lines):
            if line.lstrip().startswith("//"):
                continue
            if RULE_B_RENAME_RE.search(line):
                if _is_allowed_line(lines, idx):
                    continue
                key = (rel, line.strip())
                if key in known_exceptions:
                    seen_exceptions[key] = seen_exceptions.get(key, 0) + 1
                    if seen_exceptions[key] > 1:
                        violations.append(
                            f"rule_b@{rel}:{idx + 1}: duplicate occurrence of allowlisted line: {line.strip()}"
                        )
                    continue
                violations.append(f"rule_b@{rel}:{idx + 1}: {line.strip()}")
    return violations


class StaticAntipatternsTest(unittest.TestCase):
    # spec: specs/ap/rsi.md#R5
    # spec: specs/ap/rsi.md#R1
    def test_live_repo_passes_rules_a_and_b(self) -> None:
        self.assertEqual(scan_rule_a(REPO), [])
        self.assertEqual(scan_rule_b(REPO), [])

    # spec: specs/ap/rsi.md#R5
    def test_rule_a_flags_socket_exists_try_exists_and_metadata_in_tests(self) -> None:
        cases = (
            "if sock.exists() {}",
            "if sock.try_exists().unwrap() {}",
            "let _ = std::fs::metadata(&sock);",
        )
        for stmt in cases:
            with self.subTest(stmt=stmt), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                t = root / "crates/ap/tests/t.rs"
                t.parent.mkdir(parents=True)
                t.write_text(f"fn f() {{\n    {stmt}\n}}\n", encoding="utf-8")
                hits = scan_rule_a(root, {})
                self.assertEqual(len(hits), 1, hits)
                self.assertTrue(hits[0].startswith("rule_a@crates/ap/tests/t.rs:2:"))

    # spec: specs/ap/rsi.md#R5
    def test_rule_a_respects_allow_comment_ignores_src_and_symlink_metadata(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            t = root / "crates/ap/tests/t.rs"
            t.parent.mkdir(parents=True)
            t.write_text(
                "fn f() {\n"
                "    // antipattern-allow: explicit post-start probe\n"
                "    let _ = sock.exists();\n"
                "    let _ = std::fs::symlink_metadata(&env.sock);\n"
                "}\n",
                encoding="utf-8",
            )
            other = root / "crates/ap/src/other.rs"
            other.parent.mkdir(parents=True)
            other.write_text("fn f() { if sock.exists() {} }\n", encoding="utf-8")
            self.assertEqual(scan_rule_a(root, {}), [])

    # spec: specs/ap/rsi.md#R5
    def test_rule_a_rejects_empty_allow_reason(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            t = root / "crates/ap/tests/t.rs"
            t.parent.mkdir(parents=True)
            t.write_text("// antipattern-allow:\nlet _ = sock.exists();\n", encoding="utf-8")
            self.assertEqual(len(scan_rule_a(root, {})), 1)

    # spec: specs/ap/rsi.md#R5
    def test_rule_b_scans_whole_door_rs_and_door_subtree(self) -> None:
        for rel in ("crates/ap/src/door.rs", "crates/ap/src/door/x.rs"):
            for stmt in ("fs::rename(&a, &b)?;", "std::fs::rename(&a, &b)?;"):
                with self.subTest(rel=rel, stmt=stmt), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    f = root / rel
                    f.parent.mkdir(parents=True, exist_ok=True)
                    f.write_text(f"fn f() {{\n    {stmt}\n}}\n", encoding="utf-8")
                    hits = scan_rule_b(root, {})
                    self.assertEqual(len(hits), 1, hits)
                    self.assertTrue(hits[0].startswith(f"rule_b@{rel}:2:"))

    # spec: specs/ap/rsi.md#R5
    def test_rule_b_respects_allow_comment_and_rejects_duplicate_baseline_line(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            f = root / "crates/ap/src/door/x.rs"
            f.parent.mkdir(parents=True)
            f.write_text(
                "fn f() {\n"
                "    fs::rename(&tmp, &dst)?; // antipattern-allow: atomic json file\n"
                "}\n",
                encoding="utf-8",
            )
            self.assertEqual(scan_rule_b(root, {}), [])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            f = root / "crates/ap/src/door/service.rs"
            f.parent.mkdir(parents=True)
            f.write_text(
                "if let Err(e) = fs::rename(&tmp, &target) {\n"
                "if let Err(e) = fs::rename(&tmp, &target) {\n",
                encoding="utf-8",
            )
            hits = scan_rule_b(root)
            self.assertEqual(len(hits), 1)
            self.assertIn("duplicate occurrence", hits[0])


if __name__ == "__main__":
    unittest.main()
