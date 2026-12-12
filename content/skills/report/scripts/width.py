#!/usr/bin/env python3
"""Display width of report text: wide characters (Hangul) take two columns; see references/terminal-visuals.md.

Check (default): fenced lines over --max and box rows off their border, exit 1 when any. --box TITLE: pad stdin rows into a box.
"""
import argparse
import sys
import unicodedata


def width(text):
    total = 0
    for ch in text:
        if unicodedata.combining(ch):
            continue
        total += 2 if unicodedata.east_asian_width(ch) in ("W", "F") else 1
    return total


def check(lines, limit):
    fenced = any(line.lstrip().startswith(("```", "~~~")) for line in lines)
    inside = not fenced
    border = None
    found = []
    for number, line in enumerate(lines, 1):
        if fenced and line.lstrip().startswith(("```", "~~~")):
            inside = not inside
            border = None
            continue
        if not inside:
            continue
        w = width(line)
        if w > limit:
            found.append(f"line {number}: {w} columns")
        stripped = line.rstrip()
        if stripped.lstrip().startswith("┌") and stripped.endswith("┐"):
            border = width(stripped)
        elif border is not None and stripped.lstrip().startswith("│") and stripped.endswith("│"):
            if width(stripped) != border:
                found.append(f"line {number}: box row {width(stripped)}, border {border}")
        elif stripped.lstrip().startswith("└"):
            border = None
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
        drawn = box([line.rstrip() for line in lines], args.box, args.time)
        print("\n".join(drawn))
        return 1 if width(drawn[0]) > args.max else 0
    found = check(lines, args.max)
    for line in found:
        print(line)
    return 1 if found else 0


if __name__ == "__main__":
    sys.exit(main())
