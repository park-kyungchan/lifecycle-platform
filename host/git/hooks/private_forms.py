#!/usr/bin/env python3
"""The forms of a credential and of a person's number: the one place that spells them.

Two readers with two rules:

- scan_string: what the batch runners refuse to upload (specs/ap/batch-runners.md R11), loaded by
  scripts/ap-batch-vertex and scripts/ap-batch-claude.
- guard_form: what may not come new into a repository or a public text (host/README.md, "The form
  rule"), used by the hooks pre-commit and pre-push beside this file and by scripts/ap-pupil-texts.
  It passes over an invented value: tests are full of them.

As a program, `private_forms.py <file of roster terms>` reads one staged diff on standard input and
prints one refusal for each path and form: exit 10 without one, 11 with one, so that an empty or a
broken copy of this file, which ends otherwise, passes nothing. `private_forms.py --path` reads one
path and says by the same two whether it holds a form itself and is not to be shown. Nothing here prints or returns a
matched value. Installed as /usr/local/lib/agents-git/hooks/private_forms.py.
"""
from __future__ import annotations

import re
import sys
from collections import Counter
from typing import BinaryIO, Iterable, Iterator

SECRET_FORMS = frozenset(
    {"private_key", "github_token", "model_key", "tailnet_key", "assigned_value", "google_client_secret"}
)
PRIVATE_KEY_RE = re.compile(r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY")
GITHUB_TOKEN_RE = re.compile(
    r"(?<![A-Za-z0-9_-])(?:gh[opsur]_[A-Za-z0-9]{36,}|github_pat_[A-Za-z0-9_]{22,})"
)
MODEL_KEY_RE = re.compile(
    r"(?<![A-Za-z0-9_-])(?:sk-[A-Za-z0-9_-]{32,}|AIza[A-Za-z0-9_-]{35,})"
)
GOOGLE_SECRET_RE = re.compile(r"GOCSPX-[A-Za-z0-9_-]{28,}")
TAILNET_KEY_RE = re.compile(r"(?<![A-Za-z0-9_-])tskey-[A-Za-z0-9-]{20,}")
_ASSIGNED_NAMES = (
    "token",
    "secret",
    "password",
    "passwd",
    "apikey",
    "api_key",
    "api-key",
    "private_key",
    "access_key",
)
# From such a name to the end of its run; ASCII only, as the value is.
_NAME_RE = re.compile(r"(?ai:" + "|".join(_ASSIGNED_NAMES) + r")[A-Za-z0-9_.-]*")
_VALUE_RUN_RE = re.compile(r"[A-Za-z0-9+/=_.~-]+")
_ASCII_DIGIT_RE = re.compile(r"[0-9]")
_ASCII_LETTER_RE = re.compile(r"[A-Za-z]")
RRN_RE = re.compile(r"(?<![0-9])[0-9]{6}-[1-8][0-9]{6}(?![0-9])")  # 5 to 8: a registered foreigner
KR_MOBILE_RE = re.compile(
    r"(?<![0-9])01[016789][- ]?[0-9]{3,4}[- ]?[0-9]{4}(?![0-9])"
)
EMAIL_RE = re.compile(
    r"(?<![A-Za-z0-9._%+-])([A-Za-z0-9._%+-]+)@([A-Za-z0-9-]+(?:\.[A-Za-z0-9-]+)*\.[A-Za-z]{2,})(?![A-Za-z0-9-])"
)
_ADMITTED_EMAIL_DOMAINS = ("example.com", "example.org", "example.net")


def assigned_values(text: str) -> Iterator[str]:
    """The values of at least 32 bytes with a letter and a digit that stand behind the name of a secret."""
    n = len(text)
    for match in _NAME_RE.finditer(text):
        at = match.end()
        if at < n and text[at] in "\"'":
            at += 1
        while at < n and text[at] in " \t":
            at += 1
        for sep in (":=", "=", ":"):
            if not text.startswith(sep, at):
                continue
            v = at + len(sep)
            while v < n and text[v] in " \t":
                v += 1
            if v < n and text[v] in "\"'":
                v += 1
            vm = _VALUE_RUN_RE.match(text, v)
            if (
                vm is not None
                and vm.end() - v >= 32
                and _ASCII_DIGIT_RE.search(vm.group(0)) is not None
                and _ASCII_LETTER_RE.search(vm.group(0)) is not None
            ):
                yield vm.group(0)
                break


def _is_admitted_email(local: str, domain: str) -> bool:
    dom = domain.lower()
    if any(dom == d or dom.endswith("." + d) for d in _ADMITTED_EMAIL_DOMAINS):
        return True
    base_local = local.split("+", 1)[0].lower()
    return base_local in ("noreply", "no-reply")


def scan_string(text: str) -> str | None:
    if PRIVATE_KEY_RE.search(text):
        return "private_key"
    if GITHUB_TOKEN_RE.search(text):
        return "github_token"
    if MODEL_KEY_RE.search(text):
        return "model_key"
    if TAILNET_KEY_RE.search(text):
        return "tailnet_key"
    if any(assigned_values(text)):
        return "assigned_value"
    if GOOGLE_SECRET_RE.search(text):
        return "google_client_secret"
    if RRN_RE.search(text):
        return "rrn"
    if KR_MOBILE_RE.search(text):
        return "kr_mobile"
    for match in EMAIL_RE.finditer(text):
        if not _is_admitted_email(match.group(1), match.group(2)):
            return "email"
    return None


# --- the guard: forms in lines that are new --------------------------------------

# With +82 too, and up to three spaces, points, hyphens and brackets between its parts. A run of
# digits glued to a letter, or behind a decimal point, is an identifier or a fraction and no
# telephone number (measured: 12 such in the last 200 commits of one clone); the letter of an
# escape, as in "\n010...", is no such letter.
_GUARD_MOBILE_RE = re.compile(
    r"(?:(?<![0-9])0|\+82[ ().-]{0,3}(?:0[ ().-]{0,3})?)1[016789][ ().-]{0,3}([0-9]{3,4})[ ().-]{0,3}([0-9]{4})(?![0-9])"
)
_GLUED_BEFORE_RE = re.compile(r"(?:(?<!\\)[A-Za-z_]|[0-9]\.)\Z")
_GLUED_AFTER_RE = re.compile(r"[A-Za-z_]|\.[0-9]")
# header.payload with no signature behind it opens nothing.
_UNSIGNED_JWT_RE = re.compile(r"eyJ[A-Za-z0-9_-]+\.eyJ[A-Za-z0-9_-]+\.?")
# One with a signature needs no name of a secret before it: it stands behind "Bearer" or alone.
_SIGNED_JWT_RE = re.compile(r"eyJ[A-Za-z0-9_-]{8,}\.eyJ[A-Za-z0-9_-]{8,}\.[A-Za-z0-9_-]{16,}")
_RUNS = "01234567890 9876543210"
_INVENTED_WORD_RE = re.compile(r"(?i)fake|dummy|example|synthetic|invented|placeholder|redacted")
# Byte strings one of which stands in every line that can hold a form; the rest is not decoded.
_KEY_HINTS = (b"PRIVATE KEY", b"ghp_", b"gho_", b"ghs_", b"ghu_", b"ghr_", b"github_pat_", b"sk-", b"AIza",
              b"GOCSPX-", b"tskey-", b".eyJ")
_NAME_HINTS = tuple(name.encode("ascii") for name in _ASSIGNED_NAMES)
_NUMBER_HINT_RE = re.compile(rb"1[016789][ ().-]{0,3}[0-9]{3}|-[1-8][0-9]{6}")


def _plain(digits: str) -> bool:
    """One digit repeated, or a run up or down: 0000, 2222, 1234, 8765."""
    return len(set(digits)) == 1 or digits in _RUNS


def invented_mobile(middle: str, last: str) -> bool:
    return "0000" in (middle, last) or (_plain(middle) and _plain(last))


def _guard_mobile(text: str) -> bool:
    for m in _GUARD_MOBILE_RE.finditer(text):
        if invented_mobile(m.group(1), m.group(2)):
            continue
        if m.group(0).isdigit() and (
            _GLUED_BEFORE_RE.search(text, max(0, m.start() - 2), m.start()) or _GLUED_AFTER_RE.match(text, m.end())
        ):
            continue
        return True
    return False


def _guard_rrn(text: str) -> bool:
    for m in RRN_RE.finditer(text):
        month, day, serial = int(m.group(0)[2:4]), int(m.group(0)[4:6]), m.group(0)[8:]
        if 1 <= month <= 12 and 1 <= day <= 31 and not _plain(serial):
            return True
    return False


def guard_form(text: str) -> str | None:
    """The first form that this line may not bring, or None. A mail address is none of them."""
    if PRIVATE_KEY_RE.search(text):
        return "private_key"
    for form, pattern in (
        ("github_token", GITHUB_TOKEN_RE),
        ("model_key", MODEL_KEY_RE),
        ("tailnet_key", TAILNET_KEY_RE),
        ("google_client_secret", GOOGLE_SECRET_RE),
    ):
        if any(not _INVENTED_WORD_RE.search(m.group(0)) for m in pattern.finditer(text)):
            return form
    if any(
        not _INVENTED_WORD_RE.search(value) and not _UNSIGNED_JWT_RE.fullmatch(value) for value in assigned_values(text)
    ):
        return "assigned_value"
    if any(not _INVENTED_WORD_RE.search(m.group(0)) for m in _SIGNED_JWT_RE.finditer(text)):
        return "web_token"
    if _guard_rrn(text):
        return "rrn"
    if _guard_mobile(text):
        return "kr_mobile"
    return None


def guard_line(line: bytes) -> str | None:
    """guard_form of a line of a file, without the cost of decoding one that can hold no form."""
    if not (any(hint in line for hint in _KEY_HINTS) or _NUMBER_HINT_RE.search(line)):
        low = line.lower()
        if not any(hint in low for hint in _NAME_HINTS):
            return None
    return guard_form(line.decode("utf-8", "replace"))


def guard_text(text: str) -> str | None:
    """guard_form of a text of several lines."""
    return next((form for form in map(guard_form, text.split("\n")) if form), None)


def added_lines(diff: Iterable[bytes]) -> Iterator[tuple[bytes, bytes]]:
    """(path, line) of each added line of a patch; of a merge (--cc) only the lines that no parent has.

    A line of a hunk begins with "+", "-", " " or a backslash, so nothing in a file can pass for a header.
    """
    path, plus = b"", b""
    for raw in diff:
        line = raw.rstrip(b"\n")
        if plus and line.startswith(plus):
            yield path, line[len(plus):]
        elif line.startswith((b"diff --git ", b"diff --cc ", b"\0")):
            path, plus = b"", b""
        elif line.startswith(b"@@"):
            plus = b"+" * (len(line) - len(line.lstrip(b"@")) - 1)
        elif not plus and line.startswith(b"+++ "):
            path = line[4:].rstrip(b"\t").removeprefix(b"b/")


def path_holds_form(path: bytes) -> bool:
    """Whether a path is itself a form and is not to be shown; by both rules, since hiding one too many costs nothing."""
    text = path.decode("utf-8", "replace")
    return bool(guard_form(text) or scan_string(text) not in (None, "email"))


def refusals(found: Counter[tuple[bytes, str]], code: bytes, terms: Iterable[bytes], end: bytes = b"") -> list[bytes]:
    """One line for each path and form; a path that holds a roster term or a form is not shown."""
    out = []
    for (path, form), count in sorted(found.items()):
        hidden = not path or any(term in path for term in terms) or path_holds_form(path)
        shown = b"" if hidden else b"@" + bytes(c if 0x20 <= c != 0x7F else 0x3F for c in path)
        out.append(b"%s%s: %d added lines hold the form %s%s" % (code, shown, count, form.encode("ascii"), end))
    return out


WAY_OUT = (b"private_form: take the value out; an invented number passes as 010-0000-0000 or 010-1234-5678, "
           b"an invented key with the word example in it")


CLEAN, REFUSED = 10, 11


def main(argv: list[str], stdin: BinaryIO, stdout: BinaryIO) -> int:
    if argv[1] == "--path":
        return REFUSED if path_holds_form(stdin.read()) else CLEAN
    with open(argv[1], "rb") as handle:
        terms = [term for term in handle.read().split(b"\n") if term]
    found: Counter[tuple[bytes, str]] = Counter()
    for path, line in added_lines(stdin):
        form = guard_line(line)
        if form:
            found[path, form] += 1
    if not found:
        return CLEAN
    stdout.write(b"\n".join([*refusals(found, b"private_form_staged", terms), WAY_OUT]) + b"\n")
    stdout.flush()
    return REFUSED


if __name__ == "__main__":
    sys.exit(main(sys.argv, sys.stdin.buffer, sys.stdout.buffer))
