#!/usr/bin/env python3
"""What neither batch runner sends (specs/ap/batch-runners.md R18), shared by scripts/ap-batch-claude and scripts/ap-batch-vertex.

A path that belongs to a program with pupils' or the owner's data (host/programs.json), and a text that holds a term of the
name lists which scripts/ap-pupil-terms keeps. `--academy` opens the paths and the lists of the academy, never another's.
Raises WallError with a code; no answer of this file holds a term.
"""
from __future__ import annotations

import json
import os
import re
import sys
import unicodedata
from collections.abc import Iterator
from pathlib import Path

sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
import ap_programs as table  # noqa: E402

LISTS = "/var/lib/agent-platform/private/pupil-terms"
FIRST_LIST = "roster.json"  # searched anywhere in a text; a term of any other list only where no Hangul syllable stands before it, as in ap-pupil-terms
ACADEMY, ACADEMY_LISTS = "academy", frozenset({FIRST_LIST, "roster-lms.json"})
NEEDED = ACADEMY_LISTS | {"roster-studio.json"}  # a list that is gone would let its names pass unasked
ESCAPED_RE = re.compile(r"\\u([0-9a-fA-F]{4})")


class WallError(Exception):
    """A refusal, also when the table or a list cannot be used: a code and what may be printed with it."""

    def __init__(self, code: str, detail: object = "") -> None:
        super().__init__(code)
        self.code, self.detail = code, detail


def check_paths(academy: bool, *raw_paths: str) -> None:
    """Refuse a path, as written or through its links, that belongs to a program whose data stays here."""
    try: programs = table.load(os.environ.get("AP_PROGRAMS_FILE", "").strip() or table.TABLE)
    except table.ProgramsError as exc: raise WallError(str(exc))
    for path in (f(p) for p in raw_paths for f in (os.path.abspath, os.path.realpath)):
        row = table.holder_of(programs, path)
        if row is not None and row.data != "none" and not (academy and row.name == ACADEMY): raise WallError("program_path", {"program": row.name})


def _terms(path: Path) -> set[str]:
    """The terms of one list, by the rules of the hooks in host/git/hooks: each entry yields one, or the list is unreadable."""
    data = json.loads(path.read_bytes().decode("utf-8"), parse_int=str, parse_float=str)
    found = [{part for key in ("student_name", "student_id") if isinstance(row.get(key), str)
              for part in re.split(r"[\n\x00]", row[key]) if len(part) >= 2} for row in data]
    if not found or not all(found): raise ValueError("no term")
    return set().union(*found)


class Names:
    """The closed name lists: all of them, with `academy` those that are not the academy's, without the names that its own lists hold too."""

    def __init__(self, academy: bool) -> None:
        folder = Path(os.environ.get("AP_PUPIL_TERMS_DIR", "").strip() or LISTS)
        try:
            if not all((folder / name).is_file() for name in NEEDED): raise ValueError("a list is missing")
            lists = {p.name: _terms(p) for p in sorted(folder.glob("roster*.json"))}
        except (OSError, ValueError, TypeError, AttributeError): raise WallError("roster_unreadable")
        opened = {t for name, terms in lists.items() if academy and name in ACADEMY_LISTS for t in terms}
        closed = {name: left for name, terms in lists.items() if (left := terms - opened)}
        def pattern(terms: set[str]) -> str: return "|".join(re.escape(t) for t in sorted({*terms, *(unicodedata.normalize("NFC", t) for t in terms)}))
        parts = [pattern(terms) if name == FIRST_LIST else f"(?<![\uac00-\ud7a3])(?:{pattern(terms)})" for name, terms in closed.items()]
        self._re = re.compile("|".join(parts)) if parts else None

    def in_text(self, text: str) -> bool:
        if self._re is None: return False
        plain = ESCAPED_RE.sub(lambda m: chr(int(m.group(1), 16)), text)  # JSON inside a string
        return any(self._re.search(t) for t in {text, unicodedata.normalize("NFC", text), unicodedata.normalize("NFC", plain)})

    def in_object(self, obj: object) -> bool:
        return any(self.in_text(text) for text in _texts(obj))


def _texts(obj: object) -> Iterator[str]:
    todo = [obj]
    while todo:
        item = todo.pop()
        if isinstance(item, str): yield item
        elif isinstance(item, list): todo.extend(item)
        elif isinstance(item, dict): todo.extend(item); todo.extend(item.values())
