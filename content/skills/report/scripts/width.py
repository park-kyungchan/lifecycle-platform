#!/usr/bin/env python3
"""Display width of report text: wide characters (Hangul) take two columns; see references/terminal-visuals.md.

Check (default): fenced lines over --max, box rows off their border, a box or fence never closed and a Markdown
table outside a fence, exit 1 when any. --box TITLE: pad stdin rows into a closed box.
"""
import argparse
import re
import sys
import unicodedata

# The separator row of a Markdown table (|---|:--:|), which a terminal shows as raw pipes and dashes.
TABLE_RULE = re.compile(r"^\s*\|?\s*:?-+:?\s*(\|\s*:?-+:?\s*)+\|?\s*$")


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
    """The fence a line opens or closes (its character and length), or None."""
    stripped = line.lstrip()
    for ch in ("`", "~"):
        n = len(stripped) - len(stripped.lstrip(ch))
        if n >= 3:
            return ch, n
    return None


def check(lines, limit):
    """Findings of a draft: with a fence, only fenced lines are measured; without one, every line."""
    fenced = any(fence_of(line) for line in lines)
    opened = None  # the fence that is open: (character, length)
    opened_at = border = border_at = None
    found = []
    for number, line in enumerate(lines, 1):
        if opened is None and TABLE_RULE.match(line):
            found.append(f"line {number}: Markdown table; draw it in a text fence")
            continue
        if fenced:
            fence = fence_of(line)
            if opened is None and fence:
                opened, opened_at, border = fence, number, None
                continue
            if opened and fence and fence[0] == opened[0] and fence[1] >= opened[1] and not line.strip().strip(opened[0]):
                if border is not None:
                    found.append(f"line {border_at}: box never closed")
                opened, border = None, None
                continue
            if opened is None:
                continue
        w = width(line)
        if w > limit:
            found.append(f"line {number}: {w} columns")
        stripped = line.rstrip()
        body = stripped.lstrip()
        if body.startswith("┌") and body.endswith("┐"):
            border, border_at = width(stripped), number
        elif border is not None and body.startswith("└"):
            if not body.endswith("┘") or width(stripped) != border:
                found.append(f"line {number}: box footer {width(stripped)}, border {border}")
            border = None
        elif border is not None:
            if not (body.startswith("│") and body.endswith("│")) or width(stripped) != border:
                found.append(f"line {number}: box row {width(stripped)}, border {border}")
    if border is not None:
        found.append(f"line {border_at}: box never closed")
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
