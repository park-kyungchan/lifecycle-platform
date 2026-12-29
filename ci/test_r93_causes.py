"""Check that every R93 cause literal in ap run matches specs/ap/run.md#R93.

Kept in ci/ (which runs even when run_rust=false) so Rust sources never read
specs/ap/run.md, a path in ci/job-inputs.json's no_test set (specs/ap/ci.md#R3).
"""
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent


def _is_ident_char(ch: str) -> bool:
    return ch.isascii() and (ch.isalnum() or ch == "_")


def _find_ident_call(src: str, needle: str, start: int) -> int:
    pos = start
    while True:
        found = src.find(needle, pos)
        if found == -1:
            return -1
        if found == 0 or not _is_ident_char(src[found - 1]):
            return found
        pos = found + len(needle)


def _preview(text: str) -> str:
    return text[:60]


def _parse_str_lit(text: str) -> tuple[str, str]:
    rest = text.lstrip()
    if not rest.startswith('"'):
        raise AssertionError(f"expected string literal, got: {_preview(text)!r}")
    rest = rest[1:]
    end = rest.find('"')
    if end == -1:
        raise AssertionError(f"unterminated string literal: {_preview(rest)!r}")
    return rest[:end], rest[end + 1 :]


def _parse_until_close(text: str, open_ch: str, close_ch: str) -> tuple[str, str]:
    depth = 1
    in_str = False
    escaped = False
    for idx, ch in enumerate(text):
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch == open_ch:
            depth += 1
        elif ch == close_ch:
            depth -= 1
            if depth == 0:
                return text[:idx], text[idx + 1 :]
    raise AssertionError(f"unclosed {open_ch!r} in: {_preview(text)!r}")


def _split_top_level_commas(text: str) -> list[str]:
    parts: list[str] = []
    start = 0
    paren = brace = bracket = 0
    in_str = False
    escaped = False
    for idx, ch in enumerate(text):
        if in_str:
            if escaped:
                escaped = False
            elif ch == "\\":
                escaped = True
            elif ch == '"':
                in_str = False
            continue
        if ch == '"':
            in_str = True
        elif ch == "(":
            paren += 1
        elif ch == ")":
            paren = max(0, paren - 1)
        elif ch == "{":
            brace += 1
        elif ch == "}":
            brace = max(0, brace - 1)
        elif ch == "[":
            bracket += 1
        elif ch == "]":
            bracket = max(0, bracket - 1)
        elif ch == "," and paren == 0 and brace == 0 and bracket == 0:
            parts.append(text[start:idx])
            start = idx + 1
    if in_str:
        raise AssertionError(f"unterminated string in: {text!r}")
    parts.append(text[start:])
    if len(parts) > 1 and not parts[-1].strip():
        parts.pop()
    return parts


def _parse_const_strs(src: str) -> dict[str, str]:
    mapping: dict[str, str] = {}
    for part in src.split("const ")[1:]:
        if ":" not in part:
            continue
        name, after_name = part.split(":", 1)
        name = name.strip()
        if not name or not all(_is_ident_char(c) for c in name):
            continue
        rhs = after_name.lstrip()
        if not rhs.startswith("&str"):
            continue
        rhs = rhs[len("&str") :].lstrip()
        if not rhs.startswith("="):
            continue
        rhs = rhs[1:].lstrip()
        if rhs.startswith('"'):
            val, rest = _parse_str_lit(rhs)
            if not rest.lstrip().startswith(";"):
                raise AssertionError(f"unexpected trailing tokens in const {name}: {rhs!r}")
            if name in mapping and mapping[name] != val:
                raise AssertionError(f"conflicting const {name}: {mapping[name]!r} vs {val!r}")
            mapping[name] = val
    return mapping


def _parse_const_str_array(src: str, name: str, consts: dict[str, str]) -> list[str]:
    marker = f"const {name}:"
    idx = src.find(marker)
    if idx == -1:
        raise AssertionError(f"missing const array {name}")
    after = src[idx + len(marker) :]
    eq = after.find("=")
    if eq == -1:
        raise AssertionError(f"missing '=' in const array {name}")
    after_eq = after[eq + 1 :].lstrip()
    if not after_eq.startswith("["):
        raise AssertionError(f"expected '[' in const array {name}, got: {_preview(after_eq)!r}")
    body, rest = _parse_until_close(after_eq[1:], "[", "]")
    if not rest.lstrip().startswith(";"):
        raise AssertionError(f"unexpected trailing tokens in const array {name}: {_preview(rest)!r}")
    items = [
        _resolve_str_expr(raw, consts)
        for raw in _split_top_level_commas(body)
        if raw.strip()
    ]
    if not items:
        raise AssertionError(f"empty const array {name}")
    return items


def _resolve_str_expr(expr: str, consts: dict[str, str]) -> str:
    expr = expr.strip()
    if expr.startswith('"'):
        val, rest = _parse_str_lit(expr)
        if rest.strip():
            raise AssertionError(f"unexpected trailing tokens after string literal: {expr!r}")
        return val
    if expr in consts:
        return consts[expr]
    raise AssertionError(f"unresolved cause expression: {expr!r}")


def _parse_match_rhs(arms: str, consts: dict[str, str]) -> list[str]:
    out: list[str] = []
    for raw in _split_top_level_commas(arms):
        arm = raw.strip()
        if not arm:
            continue
        if "=>" not in arm:
            raise AssertionError(f"expected match arm with '=>', got: {arm!r}")
        _, rhs = arm.split("=>", 1)
        out.append(_resolve_str_expr(rhs, consts))
    if not out:
        raise AssertionError(f"empty match arms: {arms!r}")
    return out


class R93CausesTest(unittest.TestCase):
    # spec: specs/ap/run.md#R93
    def test_r93_cause_literals_match_spec(self):
        spec = (REPO / "specs" / "ap" / "run.md").read_text(encoding="utf-8")
        r93 = next(line for line in spec.splitlines() if line.startswith("- R93:"))
        in_spec: set[tuple[str, str]] = set()
        for level in ("place", "stage", "launch", "model", "patch", "ours"):
            marker = f"`{level}` \u2014 "
            start = r93.index(marker) + len(marker)
            rest = r93[start:]
            end = min((i for ch in (";", ".") if (i := rest.find(ch)) != -1), default=len(rest))
            seg = rest[:end]
            while (a := seg.find("`")) != -1:
                after = seg[a + 1 :]
                b = after.index("`")
                in_spec.add((after[:b], level))
                seg = after[b + 1 :]

        run_src = (REPO / "crates" / "ap" / "src" / "run.rs").read_text(encoding="utf-8")
        run_src = run_src.split("\n#[cfg(test)]\nmod tests", 1)[0]
        run_flat = " ".join(run_src.split())
        run_consts = _parse_const_strs(run_src)
        place_causes = _parse_const_str_array(run_src, "PLACE_CAUSES", run_consts)
        patch_causes = _parse_const_str_array(run_src, "PATCH_CAUSES", run_consts)

        pc_src = (REPO / "crates" / "ap" / "src" / "run" / "pc.rs").read_text(encoding="utf-8")
        stage_start = pc_src.index("pub(super) fn stage(")
        stage_end = pc_src.index("\n}\n", stage_start)
        stage_src = pc_src[stage_start:stage_end]
        stage_flat = " ".join(stage_src.split())
        stage_consts = _parse_const_strs(stage_src)

        in_code: set[tuple[str, str]] = set()

        # 1. Inspect every `not_launched(` call and verify the `unmet: "write"` branch.
        nl_def_start = run_flat.index("let not_launched = |")
        nl_def_rest = run_flat[nl_def_start + len("let not_launched = |") :]
        _, nl_after_params = nl_def_rest.split("|", 1)
        nl_brace = nl_after_params.index("{")
        nl_body, _ = _parse_until_close(nl_after_params[nl_brace + 1 :], "{", "}")
        if "if code == " not in nl_body:
            raise AssertionError(f"missing `if code ==` check in not_launched: {nl_body!r}")
        unmet_cmp = nl_body.split("if code == ", 1)[1].split("{", 1)[0]
        self.assertEqual(
            _resolve_str_expr(unmet_cmp, run_consts),
            "record_write_failed",
            "not_launched unmet=write check must match record_write_failed",
        )

        stage_level: str | None = None
        ready_level: str | None = None
        pos = 0
        while (at := _find_ident_call(run_flat, "not_launched(", pos)) != -1:
            before = run_flat[:at].rstrip()
            args, _ = _parse_until_close(run_flat[at + len("not_launched(") :], "(", ")")
            parts = _split_top_level_commas(args)
            self.assertEqual(len(parts), 3, f"unexpected not_launched() arity: not_launched({args})")
            self.assertEqual(parts[0].strip(), "record", f"unexpected first arg: not_launched({args})")
            code_expr = parts[1].strip()
            level = _resolve_str_expr(parts[2], run_consts)
            if code_expr == "code":
                if before.endswith("Err(code) => return"):
                    self.assertIsNone(stage_level, "multiple stage not_launched forwarding calls")
                    stage_level = level
                elif before.endswith("if let Some(code) = ready { return"):
                    self.assertIsNone(ready_level, "multiple ready not_launched forwarding calls")
                    ready_level = level
                else:
                    raise AssertionError(f"unexpected forwarding not_launched call after: {before!r}")
            else:
                in_code.add((_resolve_str_expr(code_expr, run_consts), level))
            pos = at + len("not_launched(")
        self.assertIsNotNone(stage_level, "missing Err(code) => return not_launched(...)")
        self.assertIsNotNone(ready_level, "missing if let Some(code) = ready { return not_launched(...) }")

        # 2. Inspect every `cause(` call (no silent skips).
        fn_cause_seen = nl_cause_seen = ended_cause_seen = False
        pos = 0
        while (at := _find_ident_call(run_flat, "cause(", pos)) != -1:
            before = run_flat[:at].rstrip()
            args, _ = _parse_until_close(run_flat[at + len("cause(") :], "(", ")")
            args_trim = args.strip()
            if args_trim == "code: &'static str, at: &'static str" and before.endswith("fn"):
                self.assertFalse(fn_cause_seen, "duplicate fn cause definition")
                fn_cause_seen = True
            elif args_trim == "code, at" and before.endswith('record["cause"] ='):
                self.assertFalse(nl_cause_seen, "duplicate not_launched cause forwarding")
                nl_cause_seen = True
            elif args_trim == "code, at" and before.endswith("|(code, at)|"):
                self.assertFalse(ended_cause_seen, "duplicate ended_cause forwarding")
                ended_cause_seen = True
            else:
                parts = _split_top_level_commas(args)
                self.assertEqual(len(parts), 2, f"unexpected cause() arity: cause({args})")
                code_expr = parts[0].strip()
                level = _resolve_str_expr(parts[1], run_consts)
                if code_expr.startswith('"') or code_expr in run_consts:
                    in_code.add((_resolve_str_expr(code_expr, run_consts), level))
                elif "PLACE_CAUSES" in code_expr:
                    for code in place_causes:
                        in_code.add((code, level))
                    uw = code_expr.find(".unwrap_or(")
                    if uw == -1:
                        raise AssertionError(f"expected .unwrap_or() in: {code_expr!r}")
                    fallback, _ = _parse_until_close(code_expr[uw + len(".unwrap_or(") :], "(", ")")
                    in_code.add((_resolve_str_expr(fallback, run_consts), level))
                else:
                    raise AssertionError(f"unrecognized cause() call: cause({args})")
            pos = at + len("cause(")
        self.assertTrue(
            fn_cause_seen and nl_cause_seen and ended_cause_seen,
            "missing expected cause() definition or forwarding sites",
        )

        # 3. Parse every `Some((` inside `ended_cause`.
        ended_start = run_flat.index("let ended_cause = ")
        ended_end = run_flat.index('record["cause"] = ended_cause.map_or', ended_start)
        ended_src = run_flat[ended_start:ended_end]
        patch_seen = False
        ended_count = 0
        pos = 0
        while (at := ended_src.find("Some((", pos)) != -1:
            inner, _ = _parse_until_close(ended_src[at + len("Some((") :], "(", ")")
            parts = _split_top_level_commas(inner)
            self.assertEqual(len(parts), 2, f"unexpected Some((...)) arity in ended_cause: Some(({inner}))")
            code_expr = parts[0].strip()
            level = _resolve_str_expr(parts[1], run_consts)
            if code_expr == "c":
                self.assertFalse(patch_seen, "duplicate PATCH_CAUSES forwarding in ended_cause")
                patch_seen = True
                for code in patch_causes:
                    in_code.add((code, level))
            elif code_expr.startswith("match "):
                after_match = code_expr[len("match ") :]
                brace = after_match.find("{")
                if brace == -1:
                    raise AssertionError(f"expected match block in: {code_expr!r}")
                arms, _ = _parse_until_close(after_match[brace + 1 :], "{", "}")
                for code in _parse_match_rhs(arms, run_consts):
                    in_code.add((code, level))
            else:
                in_code.add((_resolve_str_expr(code_expr, run_consts), level))
            ended_count += 1
            pos = at + len("Some((")
        self.assertTrue(patch_seen and ended_count >= 1, "ended_cause missing expected entries")

        # 4. Parse every `ready` error code in `make_here` with `ready_level`.
        mh_start = run_src.index("fn make_here")
        mh_end = run_src.index("\n}\n", mh_start)
        mh_flat = " ".join(run_src[mh_start:mh_end].split())
        ready_count = 0
        for needle in (".then_some(", "ready = Some("):
            pos = 0
            while (at := mh_flat.find(needle, pos)) != -1:
                arg, _ = _parse_until_close(mh_flat[at + len(needle) :], "(", ")")
                in_code.add((_resolve_str_expr(arg, run_consts), ready_level))
                ready_count += 1
                pos = at + len(needle)
        self.assertGreaterEqual(ready_count, 1, "no ready error codes found in make_here")
        for part in mh_flat.split("ready = ")[1:]:
            self.assertTrue(
                part.startswith("Some(") or part.startswith("(!ok).then_some("),
                f"unexpected ready assignment in make_here: {_preview(part)!r}",
            )

        # 5. Parse every error code in the `let prompt = match pc` block with `stage_level`.
        prompt_start = run_flat.index("let prompt = match pc {")
        prompt_end = run_flat.index("let prompt = match prompt {", prompt_start)
        prompt_src = run_flat[prompt_start:prompt_end]
        pos = 0
        while (at := prompt_src.find(".map_err(", pos)) != -1:
            arg, _ = _parse_until_close(prompt_src[at + len(".map_err(") :], "(", ")")
            arg_trim = arg.strip()
            if not arg_trim.startswith("|_|"):
                raise AssertionError(f"unexpected map_err in prompt block: {arg!r}")
            in_code.add((_resolve_str_expr(arg_trim[len("|_|") :], run_consts), stage_level))
            pos = at + len(".map_err(")
        pos = 0
        while (at := _find_ident_call(prompt_src, "Err(", pos)) != -1:
            arg, after = _parse_until_close(prompt_src[at + len("Err(") :], "(", ")")
            arg_trim = arg.strip()
            if arg_trim == "_" and after.lstrip().startswith("=>"):
                pass
            elif arg_trim == "code":
                pass
            else:
                in_code.add((_resolve_str_expr(arg_trim, run_consts), stage_level))
            pos = at + len("Err(")

        # 6. Parse every error return site in `pc::stage` with `stage_level` (no name filtering).
        self.assertNotIn(".ok_or_else(", stage_flat, "unexpected ok_or_else in pc::stage")
        pos = 0
        while (at := stage_flat.find(".map_err(", pos)) != -1:
            arg, _ = _parse_until_close(stage_flat[at + len(".map_err(") :], "(", ")")
            arg_trim = arg.strip()
            if arg_trim.startswith("|_|"):
                in_code.add((_resolve_str_expr(arg_trim[len("|_|") :], stage_consts), stage_level))
            elif arg_trim.startswith("|"):
                if "|" not in arg_trim[1:]:
                    raise AssertionError(f"unexpected map_err closure in pc::stage: {arg!r}")
                _, body = arg_trim[1:].split("|", 1)
                body_trim = body.strip()
                if not body_trim.startswith("match "):
                    raise AssertionError(f"expected match in pc::stage map_err closure: {body!r}")
                after_match = body_trim[len("match ") :]
                brace = after_match.find("{")
                if brace == -1:
                    raise AssertionError(f"expected match block in pc::stage: {body!r}")
                arms, _ = _parse_until_close(after_match[brace + 1 :], "{", "}")
                for code in _parse_match_rhs(arms, stage_consts):
                    in_code.add((code, stage_level))
            else:
                raise AssertionError(f"unexpected map_err in pc::stage: {arg!r}")
            pos = at + len(".map_err(")
        pos = 0
        while (at := stage_flat.find(".ok_or(", pos)) != -1:
            arg, _ = _parse_until_close(stage_flat[at + len(".ok_or(") :], "(", ")")
            in_code.add((_resolve_str_expr(arg, stage_consts), stage_level))
            pos = at + len(".ok_or(")
        pos = 0
        while (at := _find_ident_call(stage_flat, "Err(", pos)) != -1:
            arg, _ = _parse_until_close(stage_flat[at + len("Err(") :], "(", ")")
            in_code.add((_resolve_str_expr(arg, stage_consts), stage_level))
            pos = at + len("Err(")

        self.assertEqual(in_code, in_spec)
