"""Closed-world static antipattern invariant: Rules A & B ONLY (Wave 20 Bug #6 / Wave 21 PR-1b, S8).

Tokenizes Rust source (handling `//`, nested `/* ... */`, strings, raw strings, byte/C strings,
raw byte/C strings, char literals, raw identifiers `r#ident`, whitespace, and newlines).
- Rule A: Scans ONLY `crates/ap/tests/**/*.rs` (explicitly excluding `crates/ap/src/**`).
  Flags socket-referencing receivers (`(sock).exists()`, `socket_path.as_path().exists()`,
  `.try_exists()`, and `metadata(` excluding `symlink_metadata(`) across arbitrary whitespace
  or newlines unless allowed by a genuine single-target `// antipattern-allow: <reason>` comment
  or exact scope-qualified baseline entry.
- Rule B (S8): Scans whole files `crates/ap/src/door.rs` AND `crates/ap/src/door/**/*.rs`.
  Forbids `[std::]fs::[r#]rename[:: <...>](` across arbitrary whitespace/newlines/comments unless
  allowed by a genuine single-target `// antipattern-allow: <reason>` comment or exact
  scope-qualified baseline entry.
- NO Rule C: `"origin/main"` grep-lint is intentionally omitted (superseded by One Checkout).
"""
from __future__ import annotations

import re
import tempfile
import unittest
from dataclasses import dataclass
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent

ALLOW_RE = re.compile(r"^//\s*antipattern-allow:\s*\S+")
SOCK_IDENT_RE = re.compile(r"sock", re.IGNORECASE)

# Exact scope-qualified baseline exceptions preserved under PR-1b's zero-Rust boundary.
# Keyed by (rel_path, full_scope_path, normalized_token_signature); max count == 1.
KNOWN_RULE_A_EXCEPTIONS: dict[tuple[str, str, str], str] = {
    (
        "crates/ap/tests/door_service.rs",
        "TempEnv::start_daemon",
        "self.sock.exists(",
    ): "pre-existing daemon readiness poll in TempEnv::start_daemon(); remove or tag in follow-up Rust PR",
}
KNOWN_RULE_B_EXCEPTIONS: dict[tuple[str, str, str], str] = {
    (
        "crates/ap/src/door/service.rs",
        "save_caps_map",
        "fs::rename(&tmp,&target)",
    ): "atomic JSON CAPS_FILE write in save_caps_map(), not a socket rename; tag in follow-up Rust PR",
}


@dataclass(frozen=True)
class Tok:
    kind: str  # "ident", "punct", "string", "char"
    value: str
    line: int
    end_line: int


@dataclass(frozen=True)
class Comment:
    text: str
    line: int
    inline: bool


def _tokenize_rust(text: str) -> tuple[list[Tok], list[Comment]]:
    tokens: list[Tok] = []
    comments: list[Comment] = []
    i = 0
    n = len(text)
    line = 1
    code_on_line = False

    def advance(k: int) -> None:
        nonlocal i, line, code_on_line
        chunk = text[i : i + k]
        nl = chunk.count("\n")
        if nl:
            line += nl
            code_on_line = False
        i += k

    while i < n:
        ch = text[i]
        if ch in " \t\r":
            i += 1
            continue
        if ch == "\n":
            line += 1
            code_on_line = False
            i += 1
            continue
        if text[i : i + 2] == "//":
            start = i
            start_line = line
            inline = code_on_line
            while i < n and text[i] != "\n":
                i += 1
            comments.append(Comment(text[start:i].strip(), start_line, inline))
            continue
        if text[i : i + 2] == "/*":
            start = i
            start_line = line
            inline = code_on_line
            depth = 1
            i += 2
            while i < n and depth > 0:
                if text[i : i + 2] == "/*":
                    depth += 1
                    i += 2
                elif text[i : i + 2] == "*/":
                    depth -= 1
                    i += 2
                else:
                    if text[i] == "\n":
                        line += 1
                        code_on_line = False
                    i += 1
            comments.append(Comment(text[start:i].strip(), start_line, inline))
            continue
        # Raw string literal: r#"..."#, br#"..."#, cr#"..."#
        ident_start = not (i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"))
        r_idx = -1
        if ident_start and ch == "r" and i + 1 < n and text[i + 1] in ('"', "#"):
            r_idx = i
        elif ident_start and ch in ("b", "c") and i + 2 < n and text[i + 1] == "r" and text[i + 2] in ('"', "#"):
            r_idx = i + 1
        if r_idx != -1:
            j = r_idx + 1
            hashes = 0
            while j < n and text[j] == "#":
                hashes += 1
                j += 1
            if j < n and text[j] == '"':
                end_delim = '"' + "#" * hashes
                close = text.find(end_delim, j + 1)
                if close != -1:
                    start_line = line
                    raw_val = text[i : close + len(end_delim)]
                    advance(len(raw_val))
                    tokens.append(Tok("string", raw_val, start_line, line))
                    code_on_line = True
                    continue
        # Normal / byte / C string literal: "...", b"...", c"..."
        s_idx = i if ch == '"' else (i + 1 if ident_start and ch in ("b", "c") and i + 1 < n and text[i + 1] == '"' else -1)
        if s_idx != -1:
            start = i
            start_line = line
            i = s_idx + 1
            while i < n:
                if text[i] == "\\" and i + 1 < n:
                    advance(2)
                    continue
                if text[i] == '"':
                    i += 1
                    break
                if text[i] == "\n":
                    line += 1
                i += 1
            tokens.append(Tok("string", text[start:i], start_line, line))
            code_on_line = True
            continue
        # Raw identifier `r#ident` (normalize value to `ident`).
        if ch == "r" and i + 2 < n and text[i + 1] == "#" and (text[i + 2].isalpha() or text[i + 2] == "_"):
            start = i + 2
            i = start
            while i < n and (text[i].isalnum() or text[i] == "_"):
                i += 1
            tokens.append(Tok("ident", text[start:i], line, line))
            code_on_line = True
            continue
        # Char / byte char literal vs lifetime.
        c_idx = i if ch == "'" else (i + 1 if ch == "b" and i + 1 < n and text[i + 1] == "'" else -1)
        if c_idx != -1 and c_idx + 2 < n:
            if text[c_idx + 1] == "\\":
                close = text.find("'", c_idx + 2)
                if close != -1 and close - c_idx <= 12:
                    start_line = line
                    val = text[i : close + 1]
                    i = close + 1
                    tokens.append(Tok("char", val, start_line, line))
                    code_on_line = True
                    continue
            elif text[c_idx + 2] == "'":
                tokens.append(Tok("char", text[i : c_idx + 3], line, line))
                i = c_idx + 3
                code_on_line = True
                continue
        if ch.isalpha() or ch == "_":
            start = i
            while i < n and (text[i].isalnum() or text[i] == "_"):
                i += 1
            tokens.append(Tok("ident", text[start:i], line, line))
            code_on_line = True
            continue
        if text[i : i + 2] == "::":
            tokens.append(Tok("punct", "::", line, line))
            i += 2
            code_on_line = True
            continue
        tokens.append(Tok("punct", ch, line, line))
        i += 1
        code_on_line = True
    return tokens, comments


def _enclosing_scopes(tokens: list[Tok]) -> list[str]:
    """Map each token index to its full `mod`/`impl`/`fn` scope path (e.g. `TempEnv::start_daemon`)."""
    paths: list[str] = []
    stack: list[tuple[int, str]] = []
    depth = 0
    pending: str | None = None
    i = 0
    n = len(tokens)
    while i < n:
        tok = tokens[i]
        if tok.kind == "ident" and tok.value in ("fn", "mod"):
            if i + 1 < n and tokens[i + 1].kind == "ident":
                pending = tokens[i + 1].value
        elif tok.kind == "ident" and tok.value == "impl":
            # Grab full `::`-qualified target type path (after optional `<...>` and `Trait for`).
            j = i + 1
            path_parts: list[str] = []
            angle = 0
            while j < n and tokens[j].value not in ("{", ";"):
                v = tokens[j].value
                if v == "<":
                    angle += 1
                elif v == ">":
                    angle = max(0, angle - 1)
                elif angle == 0:
                    if tokens[j].kind == "ident":
                        if v == "for":
                            path_parts = []
                        elif v == "where":
                            break
                        else:
                            path_parts.append(v)
                    elif v == "::":
                        pass
                j += 1
            if path_parts:
                pending = "::".join(path_parts)
        if tok.kind == "punct" and tok.value == "{":
            depth += 1
            if pending is not None:
                stack.append((depth, pending))
                pending = None
        elif tok.kind == "punct" and tok.value == ";":
            pending = None
        elif tok.kind == "punct" and tok.value == "}":
            if stack and stack[-1][0] == depth:
                stack.pop()
            depth = max(0, depth - 1)
        paths.append("::".join(name for _, name in stack) if stack else "<module>")
        i += 1
    return paths


def _consume_allow_comment(
    used_comments: set[int],
    allow_comments: list[Comment],
    tokens: list[Tok],
    target_line: int,
    target_end_line: int,
) -> bool:
    for c_idx, c in enumerate(allow_comments):
        if c_idx in used_comments:
            continue
        if c.inline and target_line <= c.line <= target_end_line:
            used_comments.add(c_idx)
            return True
        if not c.inline and c.line < target_line and target_line - c.line <= 2:
            if not any(c.line < t.line < target_line for t in tokens):
                used_comments.add(c_idx)
                return True
    return False


def _call_args_signature(tokens: list[Tok], open_paren_idx: int) -> tuple[str, list[Tok], int]:
    depth = 0
    inner: list[Tok] = []
    j = open_paren_idx
    while j < len(tokens):
        t = tokens[j]
        if t.kind == "punct" and t.value == "(":
            depth += 1
            if depth > 1:
                inner.append(t)
        elif t.kind == "punct" and t.value == ")":
            depth -= 1
            if depth == 0:
                return "".join(x.value for x in inner), inner, j
            inner.append(t)
        else:
            inner.append(t)
        j += 1
    return "".join(x.value for x in inner), inner, len(tokens) - 1


def _receiver_expr_tokens(tokens: list[Tok], dot_idx: int) -> tuple[int, list[Tok]]:
    """Walk backwards across chained fields, method calls `(...)`, indexes `[...]`, and parens."""
    j = dot_idx - 1
    parts: list[Tok] = []
    while j >= 0:
        t = tokens[j]
        if t.kind == "punct" and t.value in (")", "]"):
            close_ch = t.value
            open_ch = "(" if close_ch == ")" else "["
            depth = 1
            parts.append(t)
            j -= 1
            while j >= 0 and depth > 0:
                if tokens[j].kind == "punct" and tokens[j].value == close_ch:
                    depth += 1
                elif tokens[j].kind == "punct" and tokens[j].value == open_ch:
                    depth -= 1
                parts.append(tokens[j])
                j -= 1
            continue
        if t.kind == "ident":
            parts.append(t)
            j -= 1
            if j >= 0 and tokens[j].kind == "punct" and tokens[j].value == ".":
                parts.append(tokens[j])
                j -= 1
                continue
            break
        break
    parts.reverse()
    return j + 1, parts


def _skip_optional_turbofish(tokens: list[Tok], idx: int) -> int:
    """If tokens[idx] starts `::<...>`, return index right after closing `>`; else return idx."""
    if idx < len(tokens) and tokens[idx].kind == "punct" and tokens[idx].value == "::":
        if idx + 1 < len(tokens) and tokens[idx + 1].kind == "punct" and tokens[idx + 1].value == "<":
            depth = 1
            j = idx + 2
            while j < len(tokens) and depth > 0:
                if tokens[j].kind == "punct" and tokens[j].value == "<":
                    depth += 1
                elif tokens[j].kind == "punct" and tokens[j].value == ">":
                    depth -= 1
                j += 1
            return j
    return idx


def scan_rule_a(
    repo_root: Path,
    known_exceptions: dict[tuple[str, str, str], str] = KNOWN_RULE_A_EXCEPTIONS,
) -> list[str]:
    tests_dir = repo_root / "crates/ap/tests"
    if not tests_dir.is_dir():
        return []
    violations: list[str] = []
    seen_exceptions: dict[tuple[str, str, str], int] = {}

    for path in sorted(tests_dir.rglob("*.rs")):
        rel = path.relative_to(repo_root).as_posix()
        tokens, comments = _tokenize_rust(path.read_text(encoding="utf-8"))
        scopes = _enclosing_scopes(tokens)
        allow_comments = [c for c in comments if ALLOW_RE.match(c.text)]
        used_comments: set[int] = set()

        for i, tok in enumerate(tokens):
            if (
                tok.kind == "punct"
                and tok.value == "."
                and i + 2 < len(tokens)
                and tokens[i + 1].kind == "ident"
                and tokens[i + 1].value in ("exists", "try_exists")
                and tokens[i + 2].kind == "punct"
                and tokens[i + 2].value == "("
            ):
                start_idx, recv = _receiver_expr_tokens(tokens, i)
                if any(t.kind == "ident" and SOCK_IDENT_RE.search(t.value) for t in recv):
                    target_line = tokens[start_idx].line if start_idx < len(tokens) else tok.line
                    target_end_line = tokens[i + 2].end_line
                    sig = f"{''.join(t.value for t in recv)}.{tokens[i + 1].value}("
                    if _consume_allow_comment(
                        used_comments, allow_comments, tokens, target_line, target_end_line
                    ):
                        continue
                    key = (rel, scopes[i], sig)
                    if key in known_exceptions:
                        seen_exceptions[key] = seen_exceptions.get(key, 0) + 1
                        if seen_exceptions[key] > 1:
                            violations.append(
                                f"rule_a@{rel}:{tok.line}: duplicate baseline exception in {scopes[i]}: {sig}"
                            )
                        continue
                    violations.append(f"rule_a@{rel}:{tok.line}: {scopes[i]}: {sig}")
            elif (
                tok.kind == "ident"
                and tok.value == "metadata"
                and i + 1 < len(tokens)
                and tokens[i + 1].kind == "punct"
                and tokens[i + 1].value == "("
            ):
                args_sig, inner, end_idx = _call_args_signature(tokens, i + 1)
                if any(t.kind == "ident" and SOCK_IDENT_RE.search(t.value) for t in inner):
                    sig = f"metadata({args_sig})"
                    if _consume_allow_comment(
                        used_comments, allow_comments, tokens, tok.line, tokens[end_idx].end_line
                    ):
                        continue
                    key = (rel, scopes[i], sig)
                    if key in known_exceptions:
                        seen_exceptions[key] = seen_exceptions.get(key, 0) + 1
                        if seen_exceptions[key] > 1:
                            violations.append(
                                f"rule_a@{rel}:{tok.line}: duplicate baseline exception in {scopes[i]}: {sig}"
                            )
                        continue
                    violations.append(f"rule_a@{rel}:{tok.line}: {scopes[i]}: {sig}")
    return violations


def scan_rule_b(
    repo_root: Path,
    known_exceptions: dict[tuple[str, str, str], str] = KNOWN_RULE_B_EXCEPTIONS,
) -> list[str]:
    targets: list[Path] = []
    door_rs = repo_root / "crates/ap/src/door.rs"
    if door_rs.is_file():
        targets.append(door_rs)
    door_dir = repo_root / "crates/ap/src/door"
    if door_dir.is_dir():
        targets.extend(sorted(door_dir.rglob("*.rs")))

    violations: list[str] = []
    seen_exceptions: dict[tuple[str, str, str], int] = {}

    for path in targets:
        rel = path.relative_to(repo_root).as_posix()
        tokens, comments = _tokenize_rust(path.read_text(encoding="utf-8"))
        scopes = _enclosing_scopes(tokens)
        allow_comments = [c for c in comments if ALLOW_RE.match(c.text)]
        used_comments: set[int] = set()

        for i in range(len(tokens) - 3):
            if (
                tokens[i].kind == "ident"
                and tokens[i].value == "fs"
                and tokens[i + 1].kind == "punct"
                and tokens[i + 1].value == "::"
                and tokens[i + 2].kind == "ident"
                and tokens[i + 2].value == "rename"
            ):
                paren_idx = _skip_optional_turbofish(tokens, i + 3)
                if paren_idx >= len(tokens) or tokens[paren_idx].value != "(":
                    continue
                start_idx = i
                if (
                    i >= 2
                    and tokens[i - 2].kind == "ident"
                    and tokens[i - 2].value == "std"
                    and tokens[i - 1].kind == "punct"
                    and tokens[i - 1].value == "::"
                ):
                    start_idx = i - 2
                args_sig, _, end_idx = _call_args_signature(tokens, paren_idx)
                sig = f"fs::rename({args_sig})"
                target_line = tokens[start_idx].line
                target_end_line = tokens[end_idx].end_line
                if _consume_allow_comment(
                    used_comments, allow_comments, tokens, target_line, target_end_line
                ):
                    continue
                key = (rel, scopes[start_idx], sig)
                if key in known_exceptions:
                    seen_exceptions[key] = seen_exceptions.get(key, 0) + 1
                    if seen_exceptions[key] > 1:
                        violations.append(
                            f"rule_b@{rel}:{target_line}: duplicate baseline exception in {scopes[start_idx]}: {sig}"
                        )
                    continue
                violations.append(f"rule_b@{rel}:{target_line}: {scopes[start_idx]}: {sig}")
    return violations


class StaticAntipatternsTest(unittest.TestCase):
    # spec: specs/ap/rsi.md#R5
    # spec: specs/ap/rsi.md#R1
    def test_live_repo_passes_rules_a_and_b(self) -> None:
        self.assertEqual(scan_rule_a(REPO), [])
        self.assertEqual(scan_rule_b(REPO), [])

    # spec: specs/ap/rsi.md#R5
    def test_rule_a_catches_grouped_chained_and_multiline_receivers(self) -> None:
        cases = (
            "if sock.exists() {}",
            "if (sock).exists() {}",
            "if socket_path.as_path().exists() {}",
            "if socket_paths[0].exists() {}",
            "if sock\n        .exists() {}",
            "if sock.try_exists().unwrap() {}",
            "let _ = std::fs::metadata(\n    &socket_path\n);",
        )
        for stmt in cases:
            with self.subTest(stmt=stmt), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                t = root / "crates/ap/tests/t.rs"
                t.parent.mkdir(parents=True)
                t.write_text(f"fn f() {{\n    {stmt}\n}}\n", encoding="utf-8")
                hits = scan_rule_a(root, {})
                self.assertEqual(len(hits), 1, hits)
                self.assertTrue(hits[0].startswith("rule_a@crates/ap/tests/t.rs:"))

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
    def test_rule_a_and_b_reject_raw_byte_string_and_empty_allow_spoofs(self) -> None:
        for body in (
            "fn f() {\n// antipattern-allow:\nlet _ = sock.exists();\n}\n",
            'fn f() {\nlet _ = br#"\n// antipattern-allow: fake\n"#;\nlet _ = sock.exists();\n}\n',
        ):
            with self.subTest(body=body), tempfile.TemporaryDirectory() as tmp:
                root = Path(tmp)
                t = root / "crates/ap/tests/t.rs"
                t.parent.mkdir(parents=True)
                t.write_text(body, encoding="utf-8")
                self.assertEqual(len(scan_rule_a(root, {})), 1)

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            f = root / "crates/ap/src/door/x.rs"
            f.parent.mkdir(parents=True)
            f.write_text(
                'fn f() {\nlet _ = br#"\n// antipattern-allow: fake\n"#;\nfs::rename(&a, &b)?;\n}\n',
                encoding="utf-8",
            )
            self.assertEqual(len(scan_rule_b(root, {})), 1)

    # spec: specs/ap/rsi.md#R5
    def test_rule_b_catches_raw_ident_turbofish_multiline_and_spaced_renames(self) -> None:
        cases = (
            "fs::rename(&a, &b)?;",
            "std::fs::rename(&a, &b)?;",
            "std::fs::r#rename(&a, &b)?;",
            "std::fs::rename::<_, _>(&a, &b)?;",
            "fs::\nrename(&a, &b)?;",
            "std :: fs :: rename(&a, &b)?;",
        )
        for rel in ("crates/ap/src/door.rs", "crates/ap/src/door/x.rs"):
            for stmt in cases:
                with self.subTest(rel=rel, stmt=stmt), tempfile.TemporaryDirectory() as tmp:
                    root = Path(tmp)
                    f = root / rel
                    f.parent.mkdir(parents=True, exist_ok=True)
                    f.write_text(f"fn f() {{\n    {stmt}\n}}\n", encoding="utf-8")
                    hits = scan_rule_b(root, {})
                    self.assertEqual(len(hits), 1, hits)
                    self.assertTrue(hits[0].startswith(f"rule_b@{rel}:"))

    # spec: specs/ap/rsi.md#R5
    def test_rule_b_single_target_allow_and_full_scope_baseline(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            f = root / "crates/ap/src/door/x.rs"
            f.parent.mkdir(parents=True)
            f.write_text(
                "fn f() {\n"
                "    fs::rename(&tmp, &dst)?; // antipattern-allow: atomic json file\n"
                "    fs::rename(&a, &b)?;\n"
                "}\n",
                encoding="utf-8",
            )
            hits = scan_rule_b(root, {})
            self.assertEqual(len(hits), 1, hits)
            self.assertIn(":3:", hits[0])

        # Moving identical baseline call into another module/impl path must fail closed.
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            t = root / "crates/ap/tests/door_service.rs"
            t.parent.mkdir(parents=True)
            t.write_text(
                "impl other::TempEnv {\n"
                "  fn start_daemon(&self) {\n"
                "    if self.sock.exists() {}\n"
                "  }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = scan_rule_a(root)
            self.assertEqual(len(hits), 1, hits)
            self.assertIn("other::TempEnv::start_daemon", hits[0])

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            f = root / "crates/ap/src/door/service.rs"
            f.parent.mkdir(parents=True)
            f.write_text(
                "mod other {\n"
                "  fn save_caps_map() {\n"
                "    if let Err(e) = fs::rename(&tmp, &target) {}\n"
                "  }\n"
                "}\n",
                encoding="utf-8",
            )
            hits = scan_rule_b(root)
            self.assertEqual(len(hits), 1, hits)
            self.assertIn("other::save_caps_map", hits[0])


if __name__ == "__main__":
    unittest.main()
