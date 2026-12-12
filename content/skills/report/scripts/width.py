#!/usr/bin/env python3
"""Display width of report text: wide characters (Hangul) take two columns; see references/terminal-visuals.md.

Check (default): fenced lines over --max, box rows off their border, a box or fence never closed and a Markdown
table outside a fence, exit 1 when any. A line-based check of the skill's own form, not a Markdown parser: fences
at the top level or in a list item (indented at most three spaces), boxes in text fences. --box TITLE: pad stdin rows into a closed box.
"""
import argparse
import re
import sys
import unicodedata

# The delimiter row of a Markdown table (| --- | :-: |), which a terminal shows as raw pipes and dashes; it is a table
# only under a header row of as many cells.
LIST_MARKER = re.compile(r"^\s*(?:[-*+]|\d+[.)])\s+")  # a table may sit in a list item
TABLE_RULE = re.compile(r"^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)*\|?\s*$")


def cells(line):
    """The cells of a table row: the text between its pipes, outer pipes dropped (an escaped pipe stays in its cell)."""
    body = line.strip()
    body = body[1:] if body.startswith("|") else body
    body = body[:-1] if body.endswith("|") and not body.endswith("\\|") else body
    return re.split(r"(?<!\\)\|", body)


def table_at(lines, index):
    """Whether lines[index] is the delimiter row of a Markdown table: the line above, not blank, has a pipe and as
    many cells (a one-column delimiter row may have none)."""
    line = lines[index]
    if not TABLE_RULE.match(line) or index == 0:
        return False
    header = LIST_MARKER.sub("", lines[index - 1])
    return bool(header.strip()) and "|" in header and len(cells(header)) == len(cells(line))


def width(text):
    """Display columns of text: wide characters two, combining marks none, a tab to the next multiple of eight."""
    total = 0
    for ch in text:
        if ch == "\t":
            total += 8 - total % 8
        elif unicodedata.combining(ch):
            continue
        else:
            total += 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
    return total


def expand(text):
    """The text with each tab replaced by the spaces that reach the same column."""
    out = ""
    for ch in text:
        out += " " * (8 - width(out) % 8) if ch == "\t" else ch
    return out


def fence_of(line):
    """The fence a line opens or closes (its character and length), or None. As in CommonMark, a fence is indented at
    most three spaces, and a run of backticks followed by another backtick on its line is inline code, not a fence."""
    stripped = line.lstrip()
    if len(line) - len(stripped) > 3:
        return None
    for ch in ("`", "~"):
        n = len(stripped) - len(stripped.lstrip(ch))
        if n >= 3 and not (ch == "`" and "`" in stripped[n:]):
            return ch, n
    return None


def check(lines, limit):
    """Findings of a draft: with a fence, only fenced lines are measured; without one, every line. In a `text` fence
    or one without an info string (code fences hold no box), a box opens at a line starting with `┌`. A closed top
    (`┐` at its end) fixes the border every row and its footer (`└` ... `┘`) must meet; an open top fixes none and
    closes at a line of `└` and `─` only, so a chain tree's `└─ item` closes no box."""
    fenced = any(fence_of(line) for line in lines)
    opened = None  # the fence that is open: (character, length)
    opened_at = box_at = border = None
    left = 0  # the column of the open box's left border
    boxes = True  # whether the open fence (or a draft without fences) may hold a box
    found = []

    def unclosed():
        if box_at is not None:
            found.append(f"line {box_at}: box never closed")

    for number, line in enumerate(lines, 1):
        if opened is None and table_at(lines, number - 1):
            found.append(f"line {number}: Markdown table; draw it in a text fence")
            continue
        if fenced:
            fence = fence_of(line)
            if opened is None and fence:
                opened, opened_at, box_at, border = fence, number, None, None
                info = line.lstrip()[fence[1]:].split()
                boxes = not info or info[0] == "text"
                continue
            if opened and fence and fence[0] == opened[0] and fence[1] >= opened[1] and not line.strip().strip(opened[0]):
                unclosed()
                opened, box_at, border = None, None, None
                continue
            if opened is None:
                continue
        w = width(line)
        if w > limit:
            found.append(f"line {number}: {w} columns")
        stripped = line.rstrip()
        body = stripped.lstrip()
        if not boxes:
            continue
        indent = width(stripped) - width(body)
        if body.startswith("┌"):
            unclosed()
            box_at, border, left = number, (width(stripped) if body.endswith("┐") else None), indent
        elif border is not None and body.startswith("└"):
            if not body.endswith("┘") or width(stripped) != border or indent != left:
                found.append(f"line {number}: box footer {width(stripped)}, border {border}")
            box_at, border = None, None
        elif box_at is not None and re.fullmatch(r"└─+", body):
            box_at = None
        elif border is not None:
            if not (body.startswith("│") and body.endswith("│")) or width(stripped) != border or indent != left:
                found.append(f"line {number}: box row {width(stripped)}, border {border}" + (f", left {indent}, border {left}" if indent != left else ""))
    unclosed()
    if opened is not None:
        found.append(f"line {opened_at}: fence never closed")
    return found


def box(rows, title, time):
    head = "─ " + title + " "
    tail = (" " + time + " ─") if time else "─"
    inner = max([width(r) for r in rows] + [width(head) + width(tail) - 1]) + 2
    out = ["┌" + head + "─" * (inner - width(head) - width(tail)) + tail + "┐"]
    out += ["│ " + r + " " * (inner - 1 - width(r)) + "│" for r in rows]
    out.append("└" + "─" * inner + "┘")
    return out


def main():
    parser = argparse.ArgumentParser(description="Display width of report text.")
    parser.add_argument("--max", type=int, default=80)
    parser.add_argument("--box", metavar="TITLE")
    parser.add_argument("--time", default="")
    args = parser.parse_args()
    lines = sys.stdin.read().splitlines()
    if args.box is not None:
        drawn = box([expand(line.rstrip()) for line in lines], args.box, args.time)
        print("\n".join(drawn))
        return 1 if width(drawn[0]) > args.max else 0
    found = check(lines, args.max)
    for line in found:
        print(line)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
