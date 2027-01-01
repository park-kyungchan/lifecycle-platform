"""Tests that every unit of deploy/ that starts by itself (a timer, or a service with [Install] and no timer) has its place
in docs/runbooks/recover-services.md, section 5: in exactly one group, or named as in no group. On a bare host nothing
else enables it (specs/ap/deliver.md R48), so one without a place would stay asleep unseen."""
import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PAGE = "docs/runbooks/recover-services.md"


def section(page: str) -> str:
    return page.split("\n## 5. ", 1)[1].split("\n## ", 1)[0]


def groups(page: str) -> dict[str, list[str]]:
    rows = re.findall(r"^\| ([A-Z]), [^|]*\| ([^|]*)\|", section(page), re.M)
    return {letter: [n if "." in n else n + ".timer" for n in re.findall(r"`([^`]+)`", units)] for letter, units in rows}


def in_no_group(page: str) -> list[str]:
    return re.findall(r"`([^`]+\.service)`", re.search(r"In no group: ([^\n]*)", section(page)).group(1))


def units() -> set[str]:
    """What an `enable` would start: each timer, and each service with [Install] that no timer starts."""
    deploy = REPO / "deploy"
    timers = {p.name for p in deploy.glob("*.timer")}
    alone = {p.name for p in deploy.glob("*.service")
             if p.stem + ".timer" not in timers and re.search(r"^\[Install\]$", p.read_text(encoding="utf-8"), re.M)}
    return timers | alone


def faults(page: str, started: set[str]) -> list[str]:
    named = [name for group in groups(page).values() for name in group] + in_no_group(page)
    return (
        [f"{t}: has no place" for t in sorted(started - set(named))]
        + [f"{n}: has two places" for n in sorted({n for n in named if named.count(n) > 1})]
        + [f"{n}: no such unit in deploy/" for n in sorted(set(named)) if not (REPO / "deploy" / n).is_file()]
    )


class RecoverServices(unittest.TestCase):
    def setUp(self) -> None:
        self.page = (REPO / PAGE).read_text(encoding="utf-8")
        self.units = units()

    def test_every_unit_has_one_place(self) -> None:
        self.assertGreater(len(self.units), 20)
        self.assertLessEqual({"ap-battery-guard.service", "ap-pg.service", "ap-door.service"}, self.units)
        self.assertEqual(faults(self.page, self.units), [])

    def test_what_stands_in_no_group_is_named(self) -> None:
        self.assertEqual(in_no_group(self.page), ["ap-pg.service", "ap-door.service", "ont-serve.service"])

    def test_a_missing_a_double_and_an_unknown_unit_are_found(self) -> None:
        for name in ("ap-new.timer", "ap-new.service"):
            self.assertEqual(faults(self.page, self.units | {name}), [f"{name}: has no place"])
        twice = self.page.replace("`ap-merge`, then", "`ap-merge`, `ont-backup`, then")
        self.assertEqual(faults(twice, self.units), ["ont-backup.timer: has two places"])
        unknown = self.page.replace("`ap-merge`, then", "`ap-merge`, `ap-gone`, then")
        self.assertEqual(faults(unknown, self.units), ["ap-gone.timer: no such unit in deploy/"])


if __name__ == "__main__":
    unittest.main()
