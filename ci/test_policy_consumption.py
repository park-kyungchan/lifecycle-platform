"""Closed-world policy consumption invariant for `host/etc/agent-platform/policy.json`.

Guards against config <-> consumer drift (Wave 20 Bug #1 / Wave 21 PR-1b, N2, S4):
- Partitions every top-level key of `host/etc/agent-platform/policy.json` into disjoint
  `CONSUMERS`, `EXISTING_CHECKER`, and `METADATA_ONLY`.
- Enforces closed-world child keys (`set(policy[key].keys()) <= registered_leaves[key] | METADATA_ONLY_LEAVES.get(key, set())`)
  for every top-level key with >= 1 dotted leaf in `CONSUMERS`.
- Verifies structured consumer key-access regexes (never raw substring greps) against live
  repository files, anchored to merged Wave 20 `content/skills/agy-print/scripts/agy-pick`.
"""
from __future__ import annotations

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

# Each entry maps a top-level policy key (or dotted `parent.child` leaf) to a tuple of
# (repo-relative path, compiled regex matching structured key access).
CONSUMERS: dict[str, tuple[tuple[str, str], ...]] = {
    "accounts": (("crates/ap/src/measure/sessions.rs", r'\.get\("accounts"\)'),),
    "repositories": (("crates/ap/src/merge.rs", r'\.get\("repositories"\)'),),
    "reviews": (("crates/ap/src/unit/page_review.rs", r'\.get\("reviews"\)'),),
    "units": (("crates/ap/src/unit/drive.rs", r'\.get\("units"\)'),),
    "quota": (("crates/ap/src/watch/detect.rs", r'\.get\("quota"\)'),),
    "stage_tokens": (("crates/ap/src/watch/checks.rs", r'\.get\("stage_tokens"\)'),),
    "work": (("crates/ap/src/work.rs", r'\.get\("work"\)'),),
    "hosts": (("crates/ap/src/check.rs", r'\.get\("hosts"\)'),),
    "credit_grants": (("scripts/ap-credit-feed", r'\.get\("credit_grants"\)'),),
    "api": (("crates/ap/src/run.rs", r'\.get\("api"\)'),),
    "batch": (("scripts/ap-batch-vertex", r'data\.get\("batch"\)'),),
    "routing": (("crates/ap/src/policy.rs", r'\.get\("routing"\)'),),
    "writer": (("crates/ap/src/unit/page_write.rs", r'\.get\("writer"\)'),),
    "measure": (("crates/ap/src/measure/count.rs", r'\.get\("measure"\)'),),
    "scheduling": (("crates/ap/src/policy.rs", r'member_object\(policy,\s*"scheduling"'),),
    "scheduling.lead_preference": (("crates/ap/src/policy.rs", r'"lead_preference"'),),
    "quota_routing": (
        (AGY_PICK_PATH, r'if\s+"quota_routing"\s+not\s+in\s+pol\s*:'),
        ("crates/ap/src/status/quota.rs", r'policy\.get\("quota_routing"\)'),
    ),
    "quota_routing.capacity": (
        (AGY_PICK_PATH, r'if\s+"capacity"\s+in\s+qr\s*:\s*\n\s*rc\s*=\s*qr\["capacity"\]'),
    ),
    "quota_routing.min_remaining_percent": (
        (AGY_PICK_PATH, r'if\s+"min_remaining_percent"\s+in\s+qr\s*:\s*\n\s*mrp\s*=\s*qr\["min_remaining_percent"\]'),
    ),
    "quota_routing.tiers": (
        ("crates/ap/src/status/quota.rs", r'o\s*\.get\("tiers"\)'),
    ),
}


def _partition_sets(
    consumers: dict[str, tuple[tuple[str, str], ...]],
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
    consumers: dict[str, tuple[tuple[str, str], ...]] = CONSUMERS,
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

    # Verify EXISTING_CHECKER scripts exist.
    for key, rel in existing_checker.items():
        if not (repo_root / rel).is_file():
            raise AssertionError(f"existing checker missing for {key!r}: {rel}")

    # Closed-world child-key guard (N2) for every top-level key with >= 1 dotted leaf.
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

    # Structured consumer anchor verification (S4).
    for key, checks in sorted(consumers.items()):
        if not checks:
            raise AssertionError(f"consumer key {key!r} has empty anchor list")
        for rel, pattern in checks:
            path = repo_root / rel
            if not path.is_file():
                raise AssertionError(f"consumer file missing for {key!r}: {rel}")
            text = path.read_text(encoding="utf-8")
            if re.search(pattern, text, re.MULTILINE) is None:
                raise AssertionError(
                    f"consumer anchor broken for {key!r}: /{pattern}/ not found in {rel}"
                )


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
        agy_pick_text = (REPO / AGY_PICK_PATH).read_text(encoding="utf-8")
        pattern = CONSUMERS["quota_routing.capacity"][0][1]
        self.assertIsNotNone(re.search(pattern, agy_pick_text, re.MULTILINE))
        self.assertIsNone(
            re.search(pattern, "let mut buf = Vec::with_capacity(1024);\n", re.MULTILINE)
        )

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
    def test_rejects_broken_agy_pick_capacity_consumer(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            # Mirror all referenced files, then break agy-pick's capacity consumer.
            needed = {rel for checks in CONSUMERS.values() for rel, _ in checks}
            needed.update(EXISTING_CHECKER.values())
            for rel in needed:
                dst = root / rel
                dst.parent.mkdir(parents=True, exist_ok=True)
                content = (REPO / rel).read_text(encoding="utf-8")
                if rel == AGY_PICK_PATH:
                    content = content.replace('rc = qr["capacity"]', 'rc = {}')
                dst.write_text(content, encoding="utf-8")
            with self.assertRaisesRegex(AssertionError, r"consumer anchor broken.*quota_routing\.capacity"):
                validate_policy_consumption(self.policy, root)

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
