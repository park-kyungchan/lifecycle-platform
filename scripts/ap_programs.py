#!/usr/bin/env python3
"""Read the table of programs, host/programs.json: what a program is, where it lives, which nightly copy takes it.

Shared by scripts/ap-live-copy (rows with copy "open") and scripts/ap-private-copy (rows with copy "private").
A row holds name, directory (its home), also (further homes), intent (its key in the store), repositories, data
(whose data it holds: pupils, owner or none), copy and places: directories outside its homes that hold its data, each with
`at` and `ends` (what `ends` may say is scripts/ap-census's to check). Every home and every place has one row; a finished outcome
lies in the archive as <program>-<outcome> and stays with its program. Raises ProgramsError with a code and never a path or a row.
"""
from __future__ import annotations

import dataclasses
import json
import os
import re
from pathlib import Path

HOST = Path(os.path.realpath(__file__)).parent.parent / "host"
TABLE = HOST / "programs.json"
PRIVATE = HOST / "private-copy.json"
ARCHIVE = "/root/workspace/archive"
NAME_RE = re.compile(r"[a-z][a-z0-9]*")
DATA, COPY = ("pupils", "owner", "none"), ("open", "private")


class ProgramsError(Exception):
    """The table cannot be used; str() is a code."""


@dataclasses.dataclass(frozen=True)
class Program:
    name: str
    directory: str
    also: tuple[str, ...]
    intent: str
    repositories: tuple[str, ...]
    data: str
    copy: str
    places: tuple[str, ...] = ()

    @property
    def homes(self) -> tuple[str, ...]:
        return (self.directory, *self.also)


def _home(path: object) -> bool:
    return isinstance(path, str) and path.startswith("/") and path != "/" and path == os.path.normpath(path)


def load(path: str | os.PathLike[str] = TABLE) -> tuple[Program, ...]:
    try: rows = json.loads(Path(path).read_text(encoding="utf-8"))
    except (OSError, ValueError): raise ProgramsError("programs_unreadable")
    if not isinstance(rows, list) or not rows: raise ProgramsError("programs_invalid")
    keys, out, held = {f.name for f in dataclasses.fields(Program)} - {"places"}, [], set()
    for row in rows:
        if not isinstance(row, dict) or set(row) - {"places"} != keys: raise ProgramsError("programs_invalid")
        places = row.get("places", [])
        if not isinstance(places, list) or not all(isinstance(p, dict) and _home(p.get("at")) and isinstance(p.get("ends"), str) and p["ends"] for p in places):
            raise ProgramsError("programs_invalid")
        if not all(isinstance(row[k], list) and all(isinstance(v, str) and v for v in row[k]) for k in ("also", "repositories")):
            raise ProgramsError("programs_invalid")
        if not (isinstance(row["name"], str) and NAME_RE.fullmatch(row["name"]) and isinstance(row["intent"], str) and row["intent"]):
            raise ProgramsError("programs_invalid")
        if row["data"] not in DATA or row["copy"] not in COPY: raise ProgramsError("programs_invalid")
        program = Program(**{k: tuple(v) if isinstance(v, list) else v for k, v in row.items() if k in keys}, places=tuple(p["at"] for p in places))
        if not all(_home(h) for h in program.homes): raise ProgramsError("programs_invalid")
        paths = (*program.homes, *program.places)
        if held.intersection(paths) or len(set(paths)) != len(paths) or any(p.name == program.name for p in out):
            raise ProgramsError("programs_named_twice")
        held.update(paths)
        out.append(program)
    return tuple(out)


def home_of(programs: tuple[Program, ...], path: str) -> Program | None:
    """The program that has `path` itself as a home."""
    return next((p for p in programs if path in p.homes), None)


def outcome_of(programs: tuple[Program, ...], name: str) -> Program | None:
    """The program whose finished work the archive holds under `name`: <program> or <program>-<outcome>."""
    return next((p for p in programs if name == p.name or name.startswith(p.name + "-")), None)


def holder_of(programs: tuple[Program, ...], path: str) -> Program | None:
    """The program that `path` belongs to: the one with the deepest home or place at or above it, else the one whose
    finished work in the archive holds it. `path` is absolute and normalized."""
    above = [(len(top), p) for p in programs for top in (*p.homes, *p.places) if path == top or path.startswith(top + "/")]
    if above: return max(above, key=lambda a: a[0])[1]
    return outcome_of(programs, path[len(ARCHIVE) + 1:].split("/")[0]) if path.startswith(ARCHIVE + "/") else None


def private_paths(path: str | os.PathLike[str] = PRIVATE, roots: tuple[str, str] = ("/root/workspace/work", ARCHIVE), programs: tuple[Program, ...] = ()) -> frozenset[str]:
    """Every path host/private-copy.json copies or names as left out; the open copy takes none of them.

    Both copies and the gap check decide by the direct entries of `roots` (work, archive). So a path that holds a root, a
    left-out path inside an entry that is no copied tree, and a copied one inside an entry not named itself are refused:
    private_path_not_direct. One entry need not be named: a home or a finished outcome of a program of `programs` with copy
    "private", around a directory that the table `real` names. The private copy takes such an entry by the program's own set,
    without that directory, and the open copy takes nothing of it."""
    try:
        data = json.loads(Path(path).read_text(encoding="utf-8"))
        left = {os.path.normpath(p) for p in data["left_out"]}
        trees = {os.path.normpath(p) for s in data["copy"].values() for p in s["trees"]}
        named = frozenset(left | trees | {os.path.normpath(p) for s in data["copy"].values() for p in s["databases"] if not p.startswith("postgres:")})  # a database of a container is no path
        real, (work, archive) = {os.path.normpath(p) for p in data.get("real", {})} & trees, map(os.path.normpath, roots)
        for root in (work, archive):
            for p in named:
                entry = os.path.join(root, os.path.relpath(p, root).split("/")[0])
                if p in real and p not in left:
                    owner = home_of(programs, entry) or (outcome_of(programs, os.path.basename(entry)) if root == archive else None)
                    if p.startswith(entry + "/") and owner is not None and owner.copy == "private": continue
                if os.path.commonpath((p, root)) == p or p.startswith(root + "/") and p != entry and entry not in (trees if p in left else named):
                    raise ProgramsError("private_path_not_direct")
        return named
    except (OSError, ValueError, KeyError, TypeError, AttributeError): raise ProgramsError("private_config_unreadable")
