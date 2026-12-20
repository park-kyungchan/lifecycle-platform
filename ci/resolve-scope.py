#!/usr/bin/env python3
"""Shadow-mode path-aware CI scope resolver (Wave 15, specs/ap/ci.md).

Reads `ci/job-inputs.json` (`shadow_buckets`, `no_test`, `no_test_exclude`),
classifies changed paths using union bucket semantics with fail-closed fallback
to all 7 lanes on any unmapped path, applies skip-semantics aware `needs:`
closure matching `.github/workflows/rust.yml`, and compares shadow predictions
against the legacy `steps.scope` classifier.

Modes:
  --shadow-step           Read GitHub env vars, recompute diff, emit JSON &
                          append SHADOW_ROUTING summary to $GITHUB_STEP_SUMMARY.
  --replay-git-log <N>    Evaluate the last N commits (default 50) comparing
                          shadow predictions against legacy classification.
  --paths <p1> [p2 ...]   Classify explicit repo-relative paths (debug/test).
"""
from __future__ import annotations

import argparse
from functools import lru_cache
import json
import os
from pathlib import Path
import posixpath
import re
import subprocess
import sys

REPO_ROOT = Path(__file__).resolve().parent.parent
DEFAULT_CONFIG = REPO_ROOT / "ci" / "job-inputs.json"
LANE_UNIVERSE = (
    "run_lint",
    "lint_rust_build",
    "run_rust_tests",
    "run_engine_tree",
    "run_python",
    "run_python_pg",
    "engine_changed",
)
SHA40_RE = re.compile(r"^[0-9a-f]{40}\Z")
ZERO40_RE = re.compile(r"^0{40}\Z")


def normalize_rel_path(path: str) -> str:
    """Normalize a repository-relative path to POSIX form without leading './'."""
    p = path.replace("\\", "/")
    while p.startswith("./"):
        p = p[2:]
    p = posixpath.normpath(p) if p else ""
    if p == ".":
        return ""
    return p


@lru_cache(maxsize=512)
def _compile_posix_glob(pattern: str) -> re.Pattern[str]:
    """Compile an anchored POSIX glob where `*` does not cross `/` and `**` matches 0+ segments."""
    pat = normalize_rel_path(pattern)
    out = ["^"]
    i = 0
    n = len(pat)
    while i < n:
        ch = pat[i]
        if ch == "*":
            if i + 1 < n and pat[i + 1] == "*":
                if i + 2 < n and pat[i + 2] == "/":
                    # Zero or more directory segments followed by '/'.
                    out.append("(?:[^/]+/)*")
                    i += 3
                else:
                    # '**' at end or before non-'/': matches zero or more chars including '/'.
                    out.append(".*")
                    i += 2
            else:
                out.append("[^/]*")
                i += 1
        elif ch == "?":
            out.append("[^/]")
            i += 1
        elif ch == "[":
            j = i + 1
            if j < n and pat[j] in ("!", "^"):
                j += 1
            if j < n and pat[j] == "]":
                j += 1
            while j < n and pat[j] != "]":
                j += 1
            if j >= n:
                out.append(re.escape("["))
                i += 1
            else:
                body = pat[i + 1 : j].replace("\\", "\\\\")
                if body.startswith("!"):
                    body = "^" + body[1:]
                out.append(f"[{body}]")
                i = j + 1
        else:
            out.append(re.escape(ch))
            i += 1
    out.append(r"\Z")
    return re.compile("".join(out))


def posix_glob_match(path: str, pattern: str) -> bool:
    """Return True if repo-relative `path` matches anchored POSIX glob `pattern`."""
    norm = normalize_rel_path(path)
    if not norm or norm.startswith("/") or norm == ".." or norm.startswith("../"):
        return False
    # Fast exact directory prefix only when `dir` has no wildcards (`dir/**`).
    # Patterns with wildcards in the prefix (e.g. `content/skills/**/scripts/**`) use the regex compiler.
    pat = normalize_rel_path(pattern)
    if pat.endswith("/**"):
        base = pat[:-3]
        if base and not any(ch in base for ch in "*?["):
            return norm.startswith(base + "/")
    return _compile_posix_glob(pat).match(norm) is not None


def legacy_matches(path: str, pat: str) -> bool:
    """Exact match semantics of `.github/workflows/rust.yml` `steps.scope`."""
    if pat.endswith("/**"):
        return path.startswith(pat[:-2])
    return path == pat


def load_config(config_path: Path = DEFAULT_CONFIG) -> dict:
    cfg = json.loads(config_path.read_text(encoding="utf-8"))
    universe = tuple(cfg.get("lane_universe", LANE_UNIVERSE))
    if universe != LANE_UNIVERSE:
        raise ValueError(f"unexpected lane_universe in {config_path}: {universe!r}")
    buckets = cfg.get("shadow_buckets")
    if not isinstance(buckets, dict) or not buckets:
        raise ValueError(f"missing or empty shadow_buckets in {config_path}")
    for bname, bspec in buckets.items():
        if not isinstance(bspec, dict):
            raise ValueError(f"bucket {bname!r} must be an object")
        pats = bspec.get("patterns")
        lanes = bspec.get("lanes")
        if not isinstance(pats, list) or not pats or not all(isinstance(x, str) and x for x in pats):
            raise ValueError(f"bucket {bname!r} patterns must be non-empty list of strings")
        if not isinstance(lanes, list) or not lanes or not all(x in LANE_UNIVERSE for x in lanes):
            raise ValueError(f"bucket {bname!r} lanes invalid: {lanes!r}")
    return cfg


def classify_legacy(paths: list[str], cfg: dict) -> dict[str, bool]:
    """Replicate `.github/workflows/rust.yml` `steps.scope` classifier byte-for-byte."""
    if not paths:
        return {"run_rust": True, "engine_changed": True}
    no_test = cfg["no_test"]
    exclude = cfg.get("no_test_exclude", [])
    in_no_test = lambda p: any(legacy_matches(p, pat) for pat in no_test) and not any(
        legacy_matches(p, pat) for pat in exclude
    )
    return {
        "run_rust": not all(in_no_test(p) for p in paths),
        "engine_changed": any(p == "engine" or p.startswith("engine/") for p in paths),
    }


def apply_needs_closure(flags: dict[str, bool]) -> dict[str, bool]:
    """Apply skip-semantics aware `needs:` closure matching `.github/workflows/rust.yml`.

    Skip-tolerant edges:
      - `(lint -> engine-tree)` when `lint_rust_build == False` (lint runs `Check without a Rust build`).
      - `(rust -> *)` aggregate gate (uses `always()` and validates each job against scope outputs).
    Strict edges:
      - `engine_changed` => `run_engine_tree`, `lint_rust_build`, `run_rust_tests`, `run_lint`.
      - `lint_rust_build` OR `run_rust_tests` => `run_engine_tree`, `run_lint`.
      - When `skip == False`, `run_lint` is always True.
    """
    out = {lane: bool(flags.get(lane, False)) for lane in LANE_UNIVERSE}
    out["run_lint"] = True
    if out["engine_changed"]:
        out["run_engine_tree"] = True
        out["lint_rust_build"] = True
        out["run_rust_tests"] = True
    if out["lint_rust_build"] or out["run_rust_tests"]:
        out["run_engine_tree"] = True
    return out


def resolve_paths(paths: list[str], cfg: dict) -> dict:
    """Resolve changed paths via union of matching `shadow_buckets` + skip-aware closure."""
    if not paths:
        flags = {lane: True for lane in LANE_UNIVERSE}
        return {
            "mode": cfg.get("mode", "shadow"),
            "paths_count": 0,
            "matched_buckets": [],
            "unmapped_paths": [],
            "fail_closed_reason": "empty_paths",
            "flags": flags,
            "projected_skipped_lanes": [],
        }
    buckets = cfg["shadow_buckets"]
    active: dict[str, bool] = {lane: False for lane in LANE_UNIVERSE}
    matched_buckets: set[str] = set()
    unmapped_paths: list[str] = []
    for raw in paths:
        norm = normalize_rel_path(raw)
        if not norm:
            unmapped_paths.append(raw)
            continue
        hit_any = False
        for bname, bspec in buckets.items():
            if any(posix_glob_match(norm, pat) for pat in bspec["patterns"]):
                hit_any = True
                matched_buckets.add(bname)
                for lane in bspec["lanes"]:
                    active[lane] = True
        if not hit_any:
            unmapped_paths.append(raw)
    fail_closed_reason: str | None = None
    if unmapped_paths:
        active = {lane: True for lane in LANE_UNIVERSE}
        fail_closed_reason = "unmapped_paths"
    closed = apply_needs_closure(active)
    skipped_lanes = [lane for lane in LANE_UNIVERSE if not closed[lane]]
    return {
        "mode": cfg.get("mode", "shadow"),
        "paths_count": len(paths),
        "matched_buckets": sorted(matched_buckets),
        "unmapped_paths": sorted(unmapped_paths),
        "fail_closed_reason": fail_closed_reason,
        "flags": closed,
        "projected_skipped_lanes": skipped_lanes,
    }


def git_changed_paths(repo: Path, base_sha: str, head_sha: str) -> tuple[list[str] | None, str | None]:
    """Recompute changed paths using `git diff --no-renames --name-only -z`."""
    if not (SHA40_RE.match(base_sha) and not ZERO40_RE.match(base_sha)):
        return None, "invalid_or_zero_base_sha"
    if not SHA40_RE.match(head_sha):
        return None, "invalid_head_sha"
    for label, sha in (("base", base_sha), ("head", head_sha)):
        chk = subprocess.run(
            ["git", "-c", "core.quotePath=false", "cat-file", "-e", f"{sha}^{{commit}}"],
            cwd=repo,
            capture_output=True,
        )
        if chk.returncode != 0:
            return None, f"missing_{label}_commit"
    diff = subprocess.run(
        ["git", "-c", "core.quotePath=false", "diff", "--no-renames", "--name-only", "-z", base_sha, head_sha],
        cwd=repo,
        capture_output=True,
    )
    if diff.returncode != 0:
        return None, "git_diff_failed"
    paths = [p.decode("utf-8", "surrogateescape") for p in diff.stdout.split(b"\0") if p]
    return paths, None


def format_shadow_summary(result: dict, legacy: dict[str, bool], event_name: str, base_sha: str, head_sha: str) -> str:
    flags = result["flags"]
    rows = [
        "### SHADOW_ROUTING (non-blocking)",
        "",
        f"- event: `{event_name or 'unknown'}` | base: `{base_sha[:12] if base_sha else 'none'}` | head: `{head_sha[:12] if head_sha else 'none'}`",
        f"- paths: `{result['paths_count']}` | buckets: `{', '.join(result['matched_buckets']) or 'none'}` | fail_closed: `{result['fail_closed_reason'] or 'none'}`",
        f"- legacy: `run_rust={str(legacy['run_rust']).lower()}` `engine_changed={str(legacy['engine_changed']).lower()}`",
        f"- projected_skipped_lanes: `{', '.join(result['projected_skipped_lanes']) or 'none'}`",
        "",
        "| Lane | Shadow |",
        "| --- | --- |",
    ]
    for lane in LANE_UNIVERSE:
        rows.append(f"| `{lane}` | `{str(flags[lane]).lower()}` |")
    if result["unmapped_paths"]:
        safe = lambda s: s.replace("`", "\\`")
        sample = ", ".join(f"`{safe(p)}`" for p in result["unmapped_paths"][:10])
        rows.append(f"\n- unmapped_paths (sample): {sample}")
    return "\n".join(rows) + "\n"


def run_shadow_step(cfg: dict, repo: Path = REPO_ROOT) -> int:
    event_name = os.environ.get("GITHUB_EVENT_NAME", "")
    base_sha = os.environ.get("BASE_SHA", "")
    head_sha = os.environ.get("HEAD_SHA", "")
    legacy_run_rust_raw = os.environ.get("LEGACY_RUN_RUST")
    legacy_engine_raw = os.environ.get("LEGACY_ENGINE_CHANGED")

    if event_name == "schedule":
        paths = None
        fallback_reason = "schedule_event"
    else:
        paths, fallback_reason = git_changed_paths(repo, base_sha, head_sha)

    if paths is None:
        result = {
            "mode": cfg.get("mode", "shadow"),
            "paths_count": 0,
            "matched_buckets": [],
            "unmapped_paths": [],
            "fail_closed_reason": fallback_reason,
            "flags": {lane: True for lane in LANE_UNIVERSE},
            "projected_skipped_lanes": [],
        }
        legacy = {"run_rust": True, "engine_changed": True}
    else:
        result = resolve_paths(paths, cfg)
        legacy = classify_legacy(paths, cfg)

    if legacy_run_rust_raw in ("true", "false"):
        legacy["run_rust"] = legacy_run_rust_raw == "true"
    if legacy_engine_raw in ("true", "false"):
        legacy["engine_changed"] = legacy_engine_raw == "true"

    summary_path = os.environ.get("GITHUB_STEP_SUMMARY")
    if summary_path:
        with open(summary_path, "a", encoding="utf-8") as fh:
            fh.write(format_shadow_summary(result, legacy, event_name, base_sha, head_sha))

    payload = {
        "event": event_name,
        "base_sha": base_sha,
        "head_sha": head_sha,
        "legacy": legacy,
        "shadow": result,
    }
    print(json.dumps(payload, sort_keys=True))
    return 0


def run_replay(cfg: dict, count: int, repo: Path = REPO_ROOT) -> int:
    log_proc = subprocess.run(
        ["git", "log", f"-n{count}", "--format=%H %P %s"],
        cwd=repo,
        capture_output=True,
        text=True,
        check=True,
    )
    entries = []
    skip_gains = 0
    fail_closed_count = 0
    for line in log_proc.stdout.splitlines():
        parts = line.split(" ", 2)
        if not parts:
            continue
        sha = parts[0]
        parents_raw = parts[1] if len(parts) > 1 else ""
        # Handle both single-parent and merge commits: diff against first parent.
        chk_parent = subprocess.run(
            ["git", "rev-parse", "--verify", f"{sha}^1"],
            cwd=repo,
            capture_output=True,
            text=True,
        )
        if chk_parent.returncode != 0:
            continue
        base_sha = chk_parent.stdout.strip()
        paths, err = git_changed_paths(repo, base_sha, sha)
        if paths is None:
            entries.append({"sha": sha[:12], "error": err})
            continue
        shadow = resolve_paths(paths, cfg)
        legacy = classify_legacy(paths, cfg)
        if shadow["fail_closed_reason"]:
            fail_closed_count += 1
        if legacy["run_rust"] and shadow["projected_skipped_lanes"]:
            skip_gains += 1
        entries.append(
            {
                "sha": sha[:12],
                "paths": len(paths),
                "legacy_run_rust": legacy["run_rust"],
                "legacy_engine": legacy["engine_changed"],
                "buckets": shadow["matched_buckets"],
                "unmapped": len(shadow["unmapped_paths"]),
                "fail_closed": shadow["fail_closed_reason"],
                "skipped_lanes": shadow["projected_skipped_lanes"],
            }
        )
    print(
        json.dumps(
            {
                "replayed": len(entries),
                "skip_gains": skip_gains,
                "fail_closed_count": fail_closed_count,
                "entries": entries,
            },
            indent=2,
            sort_keys=True,
        )
    )
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Shadow-mode path-aware CI scope resolver.")
    parser.add_argument("--config", type=Path, default=DEFAULT_CONFIG, help="Path to ci/job-inputs.json")
    mode = parser.add_mutually_exclusive_group(required=True)
    mode.add_argument("--shadow-step", action="store_true", help="Run as GitHub Actions shadow step.")
    mode.add_argument("--replay-git-log", type=int, metavar="N", help="Replay last N commits against legacy scope.")
    mode.add_argument("--paths", nargs="+", help="Classify explicit repo-relative paths.")
    args = parser.parse_args(argv)
    cfg = load_config(args.config)
    if args.shadow_step:
        return run_shadow_step(cfg)
    if args.replay_git_log is not None:
        if args.replay_git_log < 1:
            parser.error("--replay-git-log must be >= 1")
        return run_replay(cfg, args.replay_git_log)
    res = resolve_paths(args.paths, cfg)
    res["legacy"] = classify_legacy(args.paths, cfg)
    print(json.dumps(res, indent=2, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
