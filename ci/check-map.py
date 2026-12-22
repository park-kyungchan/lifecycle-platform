#!/usr/bin/env python3
"""Verify map.json structure and that every named component directory, entry, spec and test exists."""
import json
import re
import subprocess
import sys
from pathlib import Path

NAME_RE = re.compile(r"^[a-z0-9]+(-[a-z0-9]+)*$")


def tracked_files(root):
    try:
        out = subprocess.run(
            ["git", "-c", "core.quotePath=false", "ls-files", "-z"],
            cwd=str(root),
            capture_output=True,
            check=True,
        ).stdout
    except Exception:
        return None
    return [p.decode("utf-8", "surrogateescape") for p in out.split(b"\0") if p]


def bad_path(p):
    return not isinstance(p, str) or p == "" or "*" in p or p.startswith("/") or ".." in p.split("/")


def path_missing(p, tracked):
    if p.endswith("/"):
        return not any(t.startswith(p) for t in tracked)
    return p not in tracked


def main():
    root = Path.cwd()
    tracked = tracked_files(root)
    if tracked is None:
        print("map_unreadable git ls-files failed")
        return 1
    tracked_set = set(tracked)
    try:
        data = json.loads((root / "map.json").read_bytes().decode("utf-8"))
    except Exception as e:
        print(f"map_unreadable {e}")
        return 1
    if not isinstance(data, dict) or not isinstance(data.get("components"), list):
        print("component_invalid components")
        return 1

    faults, seen = [], set()
    for idx, comp in enumerate(data["components"]):
        label = f"components[{idx}]"
        if not isinstance(comp, dict):
            faults.append(f"component_invalid {label}")
            continue
        name = comp.get("name")
        if not isinstance(name, str) or not NAME_RE.match(name):
            faults.append(f"component_invalid {label}.name")
        elif name in seen:
            faults.append(f"name_repeated {name}")
        else:
            seen.add(name)
        purpose = comp.get("purpose")
        if not isinstance(purpose, str) or purpose == "" or len(purpose) > 160:
            faults.append(f"component_invalid {label}.purpose")
        for key in ("paths", "entry", "spec", "tests"):
            v = comp.get(key)
            if not isinstance(v, list) or (key == "paths" and not v) or not all(isinstance(x, str) for x in v):
                faults.append(f"component_invalid {label}.{key}")
                continue
            for p in v:
                if bad_path(p) or (key == "paths" and not p.endswith("/")):
                    faults.append(f"component_invalid {p}")
                elif path_missing(p, tracked_set):
                    faults.append(f"path_missing {p}")

    for f in faults:
        print(f)
    return 1 if faults else 0


if __name__ == "__main__":
    sys.exit(main())
