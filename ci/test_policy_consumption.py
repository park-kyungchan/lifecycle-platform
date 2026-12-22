"""Closed-world policy consumption invariant for `host/etc/agent-platform/policy.json`.

Guards against config <-> consumer drift (Wave 20 Bug #1 / Wave 21 PR-1b, N2, S4):
- Partitions every top-level key of `host/etc/agent-platform/policy.json` into disjoint
  `CONSUMERS`, `EXISTING_CHECKER`, and `METADATA_ONLY`.
- Enforces closed-world child keys (`set(policy[key].keys()) <= registered_leaves[key] | METADATA_ONLY_LEAVES.get(key, set())`)
  for every top-level key with >= 1 dotted leaf in `CONSUMERS`.
- Verifies structured executable key-access consumers: Python files are parsed with `ast`
  (skipping statically dead `if False:` / truthy-`else` branches, comments, and inert strings);
  Rust files strip comments, raw strings (`r#"..."#`), byte strings (`b"..."`, `br#"..."#`),
  and C-strings (`c"..."`, `cr#"..."#`) before structured key-access matching.
"""
from __future__ import annotations

import ast
import json
import re
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
POLICY_PATH = REPO / "host/etc/agent-platform/policy.json"
AGY_PICK_PATH = "content/skills/agy-print/scripts/agy-pick"

EXISTING_CHECKER: dict[str, str] = {
    "models": "ci/check-policy-model-lists.py",
}

METADATA_ONLY: frozenset[str] = frozenset()

METADATA_ONLY_LEAVES: dict[str, frozenset[str]] = {}


def _strip_rust_non_code(text: str) -> str:
    """Strip Rust comments and raw/byte/C string literals while preserving plain `"..."` tokens."""
    out: list[str] = []
    i = 0
    n = len(text)
    while i < n:
        ch = text[i]
        nxt = text[i + 1] if i + 1 < n else ""
        if ch == "/" and nxt == "/":
            i += 2
            while i < n and text[i] != "\n":
                i += 1
            continue
        if ch == "/" and nxt == "*":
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
                        out.append("\n")
                    i += 1
            out.append(" ")
            continue
        # Skip char / byte char literals so `'"'` never desynchronizes string scanning.
        ident_start = not (i > 0 and (text[i - 1].isalnum() or text[i - 1] == "_"))
        c_idx = i if ch == "'" else (i + 1 if ident_start and ch == "b" and nxt == "'" else -1)
        if c_idx != -1 and c_idx + 2 < n:
            if text[c_idx + 1] == "\\":
                close = text.find("'", c_idx + 2)
                if close != -1 and close - c_idx <= 12:
                    out.append(text[i : close + 1])
                    i = close + 1
                    continue
            elif text[c_idx + 2] == "'":
                out.append(text[i : c_idx + 3])
                i = c_idx + 3
                continue
        # Raw / raw-byte / raw-C strings: r#"..."#, br#"..."#, cr#"..."#
        r_idx = -1
        if ident_start and ch == "r" and nxt in ('"', "#"):
            r_idx = i
        elif ident_start and ch in ("b", "c") and nxt == "r" and i + 2 < n and text[i + 2] in ('"', "#"):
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
                    out.append(" " * 2 + "\n" * text[i : close + len(end_delim)].count("\n"))
                    i = close + len(end_delim)
                    continue
        # Byte / C strings: b"...", c"..."
        if ident_start and ch in ("b", "c") and nxt == '"':
            j = i + 2
            nl = 0
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    nl += text[j : j + 2].count("\n")
                    j += 2
                    continue
                if text[j] == "\n":
                    nl += 1
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            out.append(" " + "\n" * nl)
            i = j
            continue
        if ch == '"':
            j = i + 1
            while j < n:
                if text[j] == "\\" and j + 1 < n:
                    j += 2
                    continue
                if text[j] == '"':
                    j += 1
                    break
                j += 1
            out.append(text[i:j])
            i = j
            continue
        out.append(ch)
        i += 1
    return "".join(out)


def _const_truthiness(node: ast.AST) -> bool | None:
    if isinstance(node, ast.Constant):
        return bool(node.value)
    if isinstance(node, ast.UnaryOp) and isinstance(node.op, ast.Not):
        inner = _const_truthiness(node.operand)
        return (not inner) if inner is not None else None
    if isinstance(node, ast.BoolOp):
        vals = [_const_truthiness(v) for v in node.values]
        if isinstance(node.op, ast.And):
            if any(v is False for v in vals):
                return False
            if all(v is True for v in vals):
                return True
        elif isinstance(node.op, ast.Or):
            if any(v is True for v in vals):
                return True
            if all(v is False for v in vals):
                return False
    return None


def _walk_live_nodes(root: ast.AST):
    """Yield AST nodes while pruning statically unreachable `if False:` / truthy-`else` branches."""
    stack: list[ast.AST] = [root]
    while stack:
        node = stack.pop()
        yield node
        if isinstance(node, ast.If):
            truth = _const_truthiness(node.test)
            stack.append(node.test)
            if truth is False:
                stack.extend(node.orelse)
            elif truth is True:
                stack.extend(node.body)
            else:
                stack.extend(node.body)
                stack.extend(node.orelse)
        else:
            stack.extend(ast.iter_child_nodes(node))


def _py_has_dict_key_get(tree: ast.AST, key: str, *, receiver: str | None = None) -> bool:
    for node in _walk_live_nodes(tree):
        if (
            isinstance(node, ast.Call)
            and isinstance(node.func, ast.Attribute)
            and node.func.attr == "get"
            and node.args
            and isinstance(node.args[0], ast.Constant)
            and node.args[0].value == key
        ):
            if receiver is None or (isinstance(node.func.value, ast.Name) and node.func.value.id == receiver):
                return True
    return False


def _py_has_dict_membership_and_subscript(tree: ast.AST, key: str, receiver: str) -> bool:
    has_in = False
    has_sub = False
    for node in _walk_live_nodes(tree):
        if isinstance(node, ast.Compare) and isinstance(node.left, ast.Constant) and node.left.value == key:
            if any(isinstance(op, (ast.In, ast.NotIn)) for op in node.ops):
                if any(isinstance(c, ast.Name) and c.id == receiver for c in node.comparators):
                    has_in = True
        if (
            isinstance(node, ast.Subscript)
            and isinstance(node.value, ast.Name)
            and node.value.id == receiver
            and isinstance(node.slice, ast.Constant)
            and node.slice.value == key
        ):
            has_sub = True
    return has_in and has_sub


def _py_has_membership(tree: ast.AST, key: str, receiver: str) -> bool:
    for node in _walk_live_nodes(tree):
        if isinstance(node, ast.Compare) and isinstance(node.left, ast.Constant) and node.left.value == key:
            if any(isinstance(op, (ast.In, ast.NotIn)) for op in node.ops):
                if any(isinstance(c, ast.Name) and c.id == receiver for c in node.comparators):
                    return True
    return False


def _rust_anchor(rel: str, pattern: str) -> tuple[str, str, str]:
    return (rel, "rust_regex", pattern)


def _py_anchor(rel: str, mode: str, key: str, receiver: str) -> tuple[str, str, str]:
    return (rel, f"py_{mode}", f"{receiver}:{key}")


CONSUMERS: dict[str, tuple[tuple[str, str, str], ...]] = {
    "accounts": (_rust_anchor("crates/ap/src/measure/sessions.rs", r'\.get\("accounts"\)'),),
    "repositories": (_rust_anchor("crates/ap/src/merge.rs", r'\.get\("repositories"\)'),),
    "reviews": (_rust_anchor("crates/ap/src/unit/page_review.rs", r'\.get\("reviews"\)'),),
    "units": (_rust_anchor("crates/ap/src/unit/drive.rs", r'\.get\("units"\)'),),
    "quota": (_rust_anchor("crates/ap/src/watch/detect.rs", r'\.get\("quota"\)'),),
    "stage_tokens": (_rust_anchor("crates/ap/src/watch/checks.rs", r'\.get\("stage_tokens"\)'),),
    "work": (_rust_anchor("crates/ap/src/work.rs", r'\.get\("work"\)'),),
    "hosts": (_rust_anchor("crates/ap/src/check.rs", r'\.get\("hosts"\)'),),
    "credit_grants": (_py_anchor("scripts/ap-credit-feed", "get", "credit_grants", ""),),
    "api": (_rust_anchor("crates/ap/src/run.rs", r'\.get\("api"\)'),),
    "batch": (_py_anchor("scripts/ap-batch-vertex", "get", "batch", "data"),),
    "routing": (_rust_anchor("crates/ap/src/policy.rs", r'\.get\("routing"\)'),),
    "writer": (_rust_anchor("crates/ap/src/unit/page_write.rs", r'\.get\("writer"\)'),),
    "measure": (_rust_anchor("crates/ap/src/measure/count.rs", r'\.get\("measure"\)'),),
    "scheduling": (_rust_anchor("crates/ap/src/policy.rs", r'member_object\(\s*policy\s*,\s*"scheduling"\s*,'),),
    "scheduling.lead_preference": (
        _rust_anchor(
            "crates/ap/src/policy.rs",
            r'member_object\(\s*policy\s*,\s*"scheduling"\s*,\s*&\s*\[\s*"lead_preference"\s*\]\s*\)',
        ),
    ),
    "quota_routing": (
        _py_anchor(AGY_PICK_PATH, "membership", "quota_routing", "pol"),
        _rust_anchor("crates/ap/src/status/quota.rs", r'policy\s*\.get\("quota_routing"\)'),
    ),
    "quota_routing.capacity": (
        _py_anchor(AGY_PICK_PATH, "sub", "capacity", "qr"),
    ),
    "quota_routing.min_remaining_percent": (
        _py_anchor(AGY_PICK_PATH, "sub", "min_remaining_percent", "qr"),
    ),
    "quota_routing.tiers": (
        _rust_anchor("crates/ap/src/status/quota.rs", r'o\s*\.get\("tiers"\)'),
    ),
    "deliver": (_rust_anchor("crates/ap/src/policy.rs", r'member_object\(\s*policy\s*,\s*"deliver"\s*,'),),
    "deliver.train_release": (_rust_anchor("crates/ap/src/policy.rs", r'\.get\("train_release"\)'),),
    "owing_use": (
        _rust_anchor("crates/ap/src/orchestrate.rs", r'\.get\("owing_use"\)'),
    ),
    "owing_use.legacy_manual_cutoff": (
        _rust_anchor("crates/ap/src/orchestrate.rs", r'\.get\("legacy_manual_cutoff"\)'),
    ),
}


def _check_anchor(repo_root: Path, key: str, rel: str, kind: str, spec: str) -> None:
    path = repo_root / rel
    if not path.is_file():
        raise AssertionError(f"consumer file missing for {key!r}: {rel}")
    text = path.read_text(encoding="utf-8")
    if kind == "rust_regex":
        code = _strip_rust_non_code(text)
        if re.search(spec, code, re.MULTILINE) is None:
            raise AssertionError(
                f"consumer anchor broken for {key!r}: /{spec}/ not found in executable code of {rel}"
            )
    elif kind.startswith("py_"):
        try:
            tree = ast.parse(text, filename=rel)
        except SyntaxError as exc:
            raise AssertionError(f"consumer file {rel} failed Python parse: {exc}") from exc
        receiver, target_key = spec.split(":", 1)
        ok = False
        if kind == "py_get":
            ok = _py_has_dict_key_get(tree, target_key, receiver=receiver or None)
        elif kind == "py_membership":
            ok = _py_has_membership(tree, target_key, receiver)
        elif kind == "py_sub":
            ok = _py_has_dict_membership_and_subscript(tree, target_key, receiver)
        if not ok:
            raise AssertionError(
                f"consumer anchor broken for {key!r}: Python AST {kind}({spec!r}) not found in {rel}"
            )
    else:
        raise AssertionError(f"unknown anchor kind {kind!r} for {key!r}")


def _partition_sets(
    consumers: dict[str, tuple[tuple[str, str, str], ...]],
    existing_checker: dict[str, str],
    metadata_only: frozenset[str],
) -> tuple[set[str], dict[str, set[str]]]:
    top_consumers = {k for k in consumers if "." not in k}
    leaf_map: dict[str, set[str]] = {}
    for k in consumers:
        if "." in k:
            parent, child = k.split(".", 1)
            if "." in child:
                raise AssertionError(f"unsupported nested leaf depth > 2: {k!r}")
            leaf_map.setdefault(parent, set()).add(child)

    overlap_ce = top_consumers & set(existing_checker)
    overlap_cm = top_consumers & set(metadata_only)
    overlap_em = set(existing_checker) & set(metadata_only)
    if overlap_ce or overlap_cm or overlap_em:
        raise AssertionError(
            f"disjoint partition violated: ce={sorted(overlap_ce)} "
            f"cm={sorted(overlap_cm)} em={sorted(overlap_em)}"
        )
    return top_consumers | set(existing_checker) | set(metadata_only), leaf_map


def validate_policy_consumption(
    policy: dict,
    repo_root: Path,
    *,
    consumers: dict[str, tuple[tuple[str, str, str], ...]] = CONSUMERS,
    existing_checker: dict[str, str] = EXISTING_CHECKER,
    metadata_only: frozenset[str] = METADATA_ONLY,
    metadata_only_leaves: dict[str, frozenset[str]] = METADATA_ONLY_LEAVES,
) -> None:
    if not isinstance(policy, dict):
        raise AssertionError("policy root must be a JSON object")

    known_top, registered_leaves = _partition_sets(consumers, existing_checker, metadata_only)
    actual_top = set(policy.keys())

    unknown_top = sorted(actual_top - known_top)
    if unknown_top:
        raise AssertionError(f"unregistered policy top-level key(s): {unknown_top}")

    stale_top = sorted(known_top - actual_top)
    if stale_top:
        raise AssertionError(f"stale registered policy top-level key(s): {stale_top}")

    for key, rel in existing_checker.items():
        if not (repo_root / rel).is_file():
            raise AssertionError(f"existing checker missing for {key!r}: {rel}")

    for parent, leaves in sorted(registered_leaves.items()):
        if parent not in policy:
            raise AssertionError(f"leaf parent {parent!r} absent from policy")
        sub = policy[parent]
        if not isinstance(sub, dict):
            raise AssertionError(f"policy[{parent!r}] must be an object for leaf check")
        allowed_children = set(leaves) | set(metadata_only_leaves.get(parent, frozenset()))
        actual_children = set(sub.keys())
        extra_children = sorted(actual_children - allowed_children)
        if extra_children:
            raise AssertionError(
                f"unregistered child key(s) under policy[{parent!r}]: {extra_children}"
            )
        stale_children = sorted(allowed_children - actual_children)
        if stale_children:
            raise AssertionError(
                f"stale registered child key(s) under policy[{parent!r}]: {stale_children}"
            )

    for key, checks in sorted(consumers.items()):
        if not checks:
            raise AssertionError(f"consumer key {key!r} has empty anchor list")
        for rel, kind, spec in checks:
            _check_anchor(repo_root, key, rel, kind, spec)


def _mirror_repo_for_fixture(tmp: Path, overrides: dict[str, str]) -> Path:
    needed = {rel for checks in CONSUMERS.values() for rel, _, _ in checks}
    needed.update(EXISTING_CHECKER.values())
    for rel in needed:
        dst = tmp / rel
        dst.parent.mkdir(parents=True, exist_ok=True)
        content = overrides[rel] if rel in overrides else (REPO / rel).read_text(encoding="utf-8")
        dst.write_text(content, encoding="utf-8")
    return tmp


class PolicyConsumptionTest(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.policy = json.loads(POLICY_PATH.read_text(encoding="utf-8"))

    # spec: specs/ap/rsi.md#R5
    # spec: specs/ap/rsi.md#R1
    def test_live_policy_has_closed_world_consumers(self) -> None:
        validate_policy_consumption(self.policy, REPO)

    # spec: specs/ap/rsi.md#R5
    def test_positive_fixture_matches_live_agy_pick_capacity_consumer(self) -> None:
        _check_anchor(REPO, "quota_routing.capacity", *CONSUMERS["quota_routing.capacity"][0])
        tree = ast.parse("buf = Vec_with_capacity(1024)\n")
        self.assertFalse(_py_has_dict_membership_and_subscript(tree, "capacity", "qr"))

    # spec: specs/ap/rsi.md#R5
    def test_rejects_comment_string_dead_branch_and_rust_raw_string(self) -> None:
        orig_pick = (REPO / AGY_PICK_PATH).read_text(encoding="utf-8")
        dead_branch_pick = orig_pick.replace(
            'if "capacity" in qr:\n        rc = qr["capacity"]',
            'if False:\n        if "capacity" in qr:\n            rc = qr["capacity"]',
        )
        # Keep lines intact if formatting differs slightly.
        if dead_branch_pick == orig_pick:
            dead_branch_pick = orig_pick.replace(
                'if "capacity" in qr:',
                'if False:\n        if "capacity" in qr:',
            )
        commented_pick = orig_pick.replace(
            'if "capacity" in qr:',
            'if False:  # if "capacity" in qr:',
        ).replace('rc = qr["capacity"]', 'rc = {}  # rc = qr["capacity"]')
        string_pick = orig_pick.replace(
            'if "capacity" in qr:',
            '_inert = \'if "capacity" in qr:\\n        rc = qr["capacity"]\'\n    if False:',
        ).replace('rc = qr["capacity"]', 'rc = {}')
        for label, bad_src in (
            ("comment", commented_pick),
            ("string", string_pick),
            ("dead_if_false", dead_branch_pick),
            ("dead_if_false_and", orig_pick.replace('if "capacity" in qr:', 'if False and enabled and "capacity" in qr:')),
        ):
            with self.subTest(label=label), tempfile.TemporaryDirectory() as tmp:
                root = _mirror_repo_for_fixture(Path(tmp), {AGY_PICK_PATH: bad_src})
                with self.assertRaisesRegex(AssertionError, r"consumer anchor broken.*quota_routing\.capacity"):
                    validate_policy_consumption(self.policy, root)

        orig_pol = (REPO / "crates/ap/src/policy.rs").read_text(encoding="utf-8")
        raw_str_pol = orig_pol.replace(
            'member_object(policy, "scheduling", &["lead_preference"])',
            'member_object(policy, "scheduling", &[]) /* */ ; let _fake = r#"member_object(policy, "scheduling", &["lead_preference"])"#',
        )
        with tempfile.TemporaryDirectory() as tmp:
            root = _mirror_repo_for_fixture(Path(tmp), {"crates/ap/src/policy.rs": raw_str_pol})
            with self.assertRaisesRegex(AssertionError, r"consumer anchor broken.*scheduling\.lead_preference"):
                validate_policy_consumption(self.policy, root)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_unregistered_top_level_key(self) -> None:
        pol = json.loads(json.dumps(self.policy))
        pol["mystery_knob"] = {"enabled": True}
        with self.assertRaisesRegex(AssertionError, r"unregistered policy top-level key.*mystery_knob"):
            validate_policy_consumption(pol, REPO)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_unregistered_quota_routing_child_key(self) -> None:
        pol = json.loads(json.dumps(self.policy))
        pol["quota_routing"]["new_knob"] = 42
        with self.assertRaisesRegex(AssertionError, r"unregistered child key.*quota_routing.*new_knob"):
            validate_policy_consumption(pol, REPO)

    # spec: specs/ap/rsi.md#R5
    def test_rejects_overlapping_partition(self) -> None:
        with self.assertRaisesRegex(AssertionError, "disjoint partition violated"):
            validate_policy_consumption(
                self.policy,
                REPO,
                existing_checker={"models": "ci/check-policy-model-lists.py", "quota_routing": "x.py"},
            )


if __name__ == "__main__":
    unittest.main()
