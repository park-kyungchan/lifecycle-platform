#!/usr/bin/env python3
"""CI schema-downgrade guard (Wave 19B, SF-8).

Fails closed if `ontology/work.schema.json` version in HEAD is strictly lower than the
version in `--base-ref` (default `origin/main`). PG17 migrations are strictly forward-only
(`crates/ap/src/deliver.rs:1257-1262` refuses lower schema versions with `schema_differs`).
"""
from __future__ import annotations

import argparse
import json
import subprocess
import sys
from pathlib import Path

SCHEMA_REL = "ontology/work.schema.json"


def read_version_git(root: Path, ref: str, rel: str = SCHEMA_REL) -> int | None:
    if ref.startswith("-"):
        raise ValueError(f"invalid ref: {ref}")
    cat = subprocess.run(
        ["git", "-C", str(root), "cat-file", "-e", f"{ref}:{rel}"],
        capture_output=True,
        text=True,
    )
    if cat.returncode != 0:
        # Confirm base_ref itself exists; only return None if the schema file genuinely didn't exist there.
        rev = subprocess.run(
            ["git", "-C", str(root), "rev-parse", "--verify", f"{ref}^{{commit}}"],
            capture_output=True,
            text=True,
        )
        if rev.returncode != 0:
            raise ValueError(f"cannot resolve base ref {ref}")
        return None
    cp = subprocess.run(
        ["git", "-C", str(root), "show", f"{ref}:{rel}"],
        capture_output=True,
        text=True,
    )
    if cp.returncode != 0:
        raise ValueError(f"cannot read {ref}:{rel}")
    data = json.loads(cp.stdout)
    ver = data.get("version")
    if not isinstance(ver, int):
        raise ValueError(f"{ref}:{rel} version is not an integer")
    return ver


def read_version_file(path: Path) -> int:
    data = json.loads(path.read_text(encoding="utf-8"))
    ver = data.get("version")
    if not isinstance(ver, int):
        raise ValueError(f"{path} version is not an integer")
    return ver


def check(root: Path, base_ref: str, schema_rel: str = SCHEMA_REL) -> tuple[bool, str]:
    base_ver = read_version_git(root, base_ref, schema_rel)
    head_ver = read_version_file(root / schema_rel)
    if base_ver is None:
        return True, f"schema-downgrade-guard: ok (no {schema_rel} at {base_ref}; head=v{head_ver})"
    if head_ver < base_ver:
        return (
            False,
            f"schema-downgrade-guard: REFUSED downgrade {base_ref}=v{base_ver} -> HEAD=v{head_ver} "
            f"(forward-only per deliver.rs schema_differs)",
        )
    return True, f"schema-downgrade-guard: ok ({base_ref}=v{base_ver} -> HEAD=v{head_ver})"


def main(argv: list[str] | None = None) -> int:
    ap = argparse.ArgumentParser(description="Fail if ontology/work.schema.json version decreases")
    ap.add_argument("--base-ref", default="origin/main")
    ap.add_argument("--schema", default=SCHEMA_REL)
    ap.add_argument("root", nargs="?", default=".")
    args = ap.parse_args(argv)
    try:
        ok, msg = check(Path(args.root), args.base_ref, args.schema)
    except Exception as exc:  # noqa: BLE001
        print(f"schema-downgrade-guard: ERROR {exc}", file=sys.stderr)
        return 2
    print(msg)
    return 0 if ok else 1


if __name__ == "__main__":
    raise SystemExit(main())
