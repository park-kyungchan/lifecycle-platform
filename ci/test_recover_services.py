"""Tests that every timer of deploy/ stands in exactly one group of docs/runbooks/recover-services.md, section 5: on a
bare host nothing else enables it (specs/ap/deliver.md R48), so a timer without a group would stay asleep unseen."""
import re
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
PAGE = "docs/runbooks/recover-services.md"


def groups(page: str) -> dict[str, list[str]]:
    section = page.split("\n## 5. ", 1)[1].split("\n## ", 1)[0]
    rows = re.findall(r"^\| ([A-Z]), [^|]*\| ([^|]*)\|", section, re.M)
    return {letter: [n if "." in n else n + ".timer" for n in re.findall(r"`([^`]+)`", units)] for letter, units in rows}


def faults(page: str, timers: set[str]) -> list[str]:
    named = [name for units in groups(page).values() for name in units]
    return (
        [f"{t}: in no group" for t in sorted(timers - set(named))]
        + [f"{n}: in two groups" for n in sorted({n for n in named if named.count(n) > 1})]
        + [f"{n}: no such unit in deploy/" for n in sorted(set(named)) if not (REPO / "deploy" / n).is_file()]
    )


class RecoverServices(unittest.TestCase):
    def setUp(self) -> None:
        self.page = (REPO / PAGE).read_text(encoding="utf-8")
        self.timers = {p.name for p in (REPO / "deploy").glob("*.timer")}

    def test_every_timer_has_one_group(self) -> None:
        self.assertGreater(len(self.timers), 20)
        self.assertEqual(faults(self.page, self.timers), [])

    def test_a_missing_a_double_and_an_unknown_unit_are_found(self) -> None:
        self.assertEqual(faults(self.page, self.timers | {"ap-new.timer"}), ["ap-new.timer: in no group"])
        twice = self.page.replace("`ap-merge`, then", "`ap-merge`, `ont-backup`, then")
        self.assertEqual(faults(twice, self.timers), ["ont-backup.timer: in two groups"])
        unknown = self.page.replace("`ap-merge`, then", "`ap-merge`, `ap-gone`, then")
        self.assertEqual(faults(unknown, self.timers), ["ap-gone.timer: no such unit in deploy/"])


if __name__ == "__main__":
    unittest.main()
