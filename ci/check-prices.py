#!/usr/bin/env python3
"""Verify evals/prices.tsv covers policy.json models.allowed without cross-variant contradictions.

Checks:
1. Every model in policy.json models.allowed (outside KNOWN_UNPRICED) has a non-zero row in prices.tsv.
2. No model in policy.json models.allowed matches a banned *-xhigh pattern in models.never.
3. For each model family having both `<base>@<location>` and `<base>-{low,medium,high}` rows,
   input, output, and cache_read rates agree within 2.0x unless annotated `# price-mismatch-ok: <model>`.
"""

from __future__ import annotations

import fnmatch
import json
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_POLICY = ROOT / "host" / "etc" / "agent-platform" / "policy.json"
DEFAULT_PRICES = ROOT / "evals" / "prices.tsv"

# Models intentionally left unpriced because tests assert they surface in unpriced_models.
KNOWN_UNPRICED: dict[str, str] = {}

COMPARED_KINDS = ("input", "output", "cache_read")
MAX_RATIO = 2.0
EFFORT_SUFFIX_RE = re.compile(r"^(?P<base>.+)-(low|medium|high)$")
MISMATCH_OK_RE = re.compile(r"^#\s*price-mismatch-ok:\s*(\S+)")


def load_prices(path: Path) -> tuple[dict[str, dict[str, float]], set[str], list[str]]:
    rates: dict[str, dict[str, float]] = {}
    mismatch_ok: set[str] = set()
    errors: list[str] = []
    for lineno, raw in enumerate(path.read_text(encoding="utf-8").splitlines(), start=1):
        line = raw.strip()
        if not line:
            continue
        if line.startswith("#"):
            m = MISMATCH_OK_RE.match(line)
            if m:
                mismatch_ok.add(m.group(1))
            continue
        cols = line.split("\t")
        if len(cols) != 3:
            errors.append(f"prices.tsv:{lineno}: expected 3 tab-separated columns, got {len(cols)}")
            continue
        model, kind, val_str = cols
        try:
            val = float(val_str)
        except ValueError:
            errors.append(f"prices.tsv:{lineno}: non-numeric rate for {model}/{kind}: {val_str!r}")
            continue
        rates.setdefault(model, {})[kind] = val
    return rates, mismatch_ok, errors


def check_prices(
    policy_path: Path = DEFAULT_POLICY,
    prices_path: Path = DEFAULT_PRICES,
    known_unpriced: dict[str, str] | None = None,
) -> list[str]:
    if known_unpriced is None:
        known_unpriced = KNOWN_UNPRICED
    errors: list[str] = []

    if not policy_path.is_file():
        return [f"policy file not found: {policy_path}"]
    if not prices_path.is_file():
        return [f"prices file not found: {prices_path}"]

    policy = json.loads(policy_path.read_text(encoding="utf-8"))
    models_cfg = policy.get("models", {})
    allowed = models_cfg.get("allowed", [])
    never = models_cfg.get("never", [])

    rates, mismatch_ok, parse_errors = load_prices(prices_path)
    errors.extend(parse_errors)

    def check_model(model: str, label: str) -> None:
        if model in known_unpriced:
            return
        row = rates.get(model)
        if row is None:
            errors.append(f"missing price row for {label}: {model}")
            return
        if row.get("input", 0.0) <= 0.0:
            errors.append(f"zero input price for {label}: {model}")
        if "embedding" not in model and row.get("output", 0.0) <= 0.0:
            errors.append(f"zero output price for generative {label}: {model}")

    for model in allowed:
        for pat in never:
            if fnmatch.fnmatchcase(model, pat):
                errors.append(f"policy.json models.allowed contains banned model {model!r} (matches {pat!r})")
        check_model(model, "allowed model")

    # Check any other `model` string or `models` list entry in policy.json.
    def walk_models(node: object, path: str) -> None:
        if isinstance(node, dict):
            for k, v in node.items():
                if path == ".models" and k in ("allowed", "never"):
                    continue
                if (path == ".batch" and k == "vertex") or (path == ".api" and k == "jobs"):
                    continue
                child = f"{path}.{k}"
                if k == "model" and isinstance(v, str):
                    check_model(v, f"policy.json {child}")
                elif k == "models" and isinstance(v, list):
                    for item in v:
                        if isinstance(item, str):
                            check_model(item, f"policy.json {child}")
                else:
                    walk_models(v, child)
        elif isinstance(node, list):
            for i, item in enumerate(node):
                walk_models(item, f"{path}[{i}]")

    walk_models(policy, "")

    # Check batch.vertex.models (<model>@<location>).
    vertex_models = policy.get("batch", {}).get("vertex", {}).get("models", [])
    for model in vertex_models:
        if model in known_unpriced:
            continue
        matching = [k for k in rates if k == model or k.startswith(f"{model}@")]
        if not matching:
            errors.append(f"missing price row for batch.vertex model: {model}")
            continue
        for key in matching:
            row = rates[key]
            if row.get("input", 0.0) <= 0.0:
                errors.append(f"zero input price for batch.vertex model: {key}")
            if "embedding" not in model and row.get("output", 0.0) <= 0.0:
                errors.append(f"zero output price for generative batch.vertex model: {key}")

    # Check api.jobs.*.models.
    api_jobs = policy.get("api", {}).get("jobs", {})
    for job_name, job_cfg in sorted(api_jobs.items()):
        for model in job_cfg.get("models", []):
            if model in known_unpriced:
                continue
            row = rates.get(model)
            if row is None:
                errors.append(f"missing price row for api.jobs.{job_name} model: {model}")
                continue
            if row.get("input", 0.0) <= 0.0 or row.get("output", 0.0) <= 0.0:
                errors.append(f"zero input/output price for api.jobs.{job_name} model: {model}")

    # Group effort-suffixed variants by base name, preferring `-high` when present.
    family_ref: dict[str, tuple[str, dict[str, float]]] = {}
    for model, row in sorted(rates.items()):
        m = EFFORT_SUFFIX_RE.match(model)
        if not m:
            continue
        base = m.group("base")
        if model.endswith("-high") or base not in family_ref:
            family_ref[base] = (model, row)

    for model, row in sorted(rates.items()):
        if "@" not in model:
            continue
        if model in mismatch_ok:
            continue
        base, _loc = model.split("@", 1)
        if base not in family_ref:
            continue
        ref_model, ref_row = family_ref[base]
        for kind in COMPARED_KINDS:
            a = row.get(kind, 0.0)
            b = ref_row.get(kind, 0.0)
            if a <= 0.0 and b <= 0.0:
                continue
            if (a <= 0.0) != (b <= 0.0):
                errors.append(
                    f"cross-variant price mismatch (zero vs non-zero): "
                    f"{model} {kind}={a} vs {ref_model} {kind}={b}"
                )
                continue
            ratio = max(a, b) / min(a, b)
            if ratio > MAX_RATIO:
                errors.append(
                    f"cross-variant price mismatch ({ratio:.2f}x > {MAX_RATIO:.1f}x): "
                    f"{model} {kind}={a} vs {ref_model} {kind}={b}"
                )

    return errors


def main(argv: list[str] | None = None) -> int:
    args = list(sys.argv[1:] if argv is None else argv)
    policy_path = Path(args[0]) if len(args) >= 1 else DEFAULT_POLICY
    prices_path = Path(args[1]) if len(args) >= 2 else DEFAULT_PRICES
    errors = check_prices(policy_path, prices_path)
    if errors:
        for e in errors:
            print(f"ERROR: {e}", file=sys.stderr)
        return 1
    print("check-prices: OK")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
