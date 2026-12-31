"""Tests of host/git/hooks/private_forms.py: what the guard refuses, what it passes, and who reads the file.

Every value is invented and stands in parts, so that this file passes the guard it tests: no mobile
number of Korea has a middle part that begins with 0, and nobody is born in 2099 yet.
"""
from __future__ import annotations

import types
import unittest
from importlib import machinery, util
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
FORMS = ROOT / "host" / "git" / "hooks" / "private_forms.py"
MOBILE = ("010", "0283", "5163")
RRN = "990909-" + "3482915"
JWT = "eyJ" + "q7Rz2L" * 4 + ".eyJ" + "q7Rz2L" * 4 + "." + "q7Rz2L" * 4
KEY = "s" + "k-" + "q7Rz2Lx9" * 5


def load(path: Path) -> types.ModuleType:
    loader = machinery.SourceFileLoader(path.name.replace("-", "_").removesuffix(".py"), str(path))
    module = util.module_from_spec(util.spec_from_loader(loader.name, loader))
    loader.exec_module(module)
    return module


forms = load(FORMS)


class GuardFormTest(unittest.TestCase):
    def test_planted_values_are_named(self) -> None:
        for form, text in (
            ("kr_mobile", "-".join(MOBILE)),
            ("kr_mobile", "전화" + "".join(MOBILE) + "번"),
            ("kr_mobile", "tel: " + " ".join(MOBILE) + "."),
            ("kr_mobile", ".".join(MOBILE)),
            ("kr_mobile", '{"tel":"' + "".join(MOBILE) + '"}'),
            ("kr_mobile", "+82 " + "-".join(MOBILE)[1:]),
            ("kr_mobile", "+82-(0)" + "-".join(MOBILE)[1:]),
            ("kr_mobile", "010-0000-0000 and " + "-".join(MOBILE)),
            ("kr_mobile", " - ".join(MOBILE)),
            ("kr_mobile", "({}) {}-{}".format(*MOBILE)),
            ("kr_mobile", "{}({}){}".format(*MOBILE)),
            ("kr_mobile", "+82 (0)" + " - ".join(MOBILE)[1:]),
            ("kr_mobile", '"first\\n' + "".join(MOBILE) + '\\n"'),
            ("kr_mobile", "\\t" + "".join(MOBILE)),
            ("rrn", f"주민번호 {RRN}"),
            *(("rrn", f"외국인등록번호 990909-{digit}482915") for digit in "5678"),
            ("web_token", f"Authorization: Bearer {JWT}"),
            ("web_token", f"curl -H 'authorization: bearer {JWT}'"),
            ("model_key", KEY),
            ("model_key", "AI" + "za" + "q7Rz2" * 8),
            ("github_token", "g" + "hp_" + "q7Rz2L" * 6),
            ("github_token", "github_" + "pat_" + "q7Rz2L" * 6),
            ("tailnet_key", "ts" + "key-auth-" + "q7Rz2L" * 4),
            ("google_client_secret", "GOC" + "SPX-" + "q7Rz2Lx" * 4),
            ("private_key", "-----BEG" + "IN OPENSSH PRI" + "VATE KEY-----"),
            ("assigned_value", "API_TOK" + "EN = '" + "q7Rz2Lx9" * 4 + "'"),
            ("assigned_value", '"tok' + 'en": "eyJ' + "q7Rz2L" * 4 + ".eyJ" + "q7Rz2L" * 4 + "." + "q7Rz2L" * 4 + '"'),
        ):
            with self.subTest(form=form, text=text[:6]):
                self.assertEqual(forms.guard_form(text), form)
                self.assertEqual(forms.guard_line(text.encode()), form)
                self.assertEqual(forms.guard_text("first\n" + text + "\nlast"), form)

    def test_invented_values_and_other_numbers_pass(self) -> None:
        for text in (
            "010-0000-0000", "01000000123", "010-1234-5678", "01012345678", "+82 10-1234-5678", "010 1111 2222",
            "010-8765-4321", "000000-0000000", "900101-1234567", "900101-1000000",
            "id_" + "".join(MOBILE), "a" + "".join(MOBILE) + "f", "0." + "".join(MOBILE), "1" + "".join(MOBILE),
            "9913" + "09-3482915",  # no such month
            "990909-" + "9482915", "(010) 0000-0000", "010 - 1234 - 5678", "\\n01012345678", "2" + " - ".join(MOBILE),
            "Bearer eyJ" + "q7Rz2L" * 4 + ".eyJ" + "q7Rz2L" * 4, "Bearer " + JWT + "example",
            "s" + "k-example-" + "q7Rz2Lx9" * 5, "TOK" + "EN=fake" + "q7Rz2Lx9" * 5,
            '"tok' + 'en": "eyJ' + "q7Rz2L" * 4 + ".eyJ" + "q7Rz2L" * 4 + '.!"',  # a token without a signature
            "tok" + "en = read_the_file(path)", "someone@corp.kr", "2026-12-31T08:25:54Z",
        ):
            with self.subTest(text=text[:12]):
                self.assertIsNone(forms.guard_form(text))
                self.assertIsNone(forms.guard_line(text.encode()))

    def test_added_lines_of_patches_and_merges(self) -> None:
        patch = (
            b"diff --git a/x y.txt b/x y.txt\n--- a/x y.txt\t\n+++ b/x y.txt\t\n@@ -1,2 +1,2 @@ head\n"
            b"-gone\n+new\n+++ b/not a header\n\\ No newline at end of file\n"
            b"diff --git a/mode b/mode\nold mode 100644\nnew mode 100755\n"
            b"diff --cc m.txt\n--- a/m.txt\n+++ b/m.txt\n@@@ -1,1 -1,1 +1,3 @@@\n+ one side\n +other side\n++both lack\n"
        )
        self.assertEqual(
            list(forms.added_lines(patch.splitlines(keepends=True))),
            [(b"x y.txt", b"new"), (b"x y.txt", b"++ b/not a header"), (b"m.txt", b"both lack")],
        )

    def test_a_path_that_holds_a_form_is_not_shown(self) -> None:
        number = "".join(MOBILE)
        for path, shown in ((f"{number}.txt", False), (f"kim_{number}/a", False), (f"{RRN}.md", False), ("a/b.txt", True), ("icon@2x.png", True)):
            with self.subTest(shown=shown):
                self.assertEqual(forms.path_holds_form(path.encode()), not shown)
                found = forms.Counter({(path.encode(), "rrn"): 2})
                self.assertEqual(forms.refusals(found, b"code", []), [b"code" + (b"@" + path.encode() if shown else b"") + b": 2 added lines hold the form rrn"])

    def test_both_runners_read_this_file(self) -> None:
        for name in ("ap-batch-vertex", "ap-batch-claude"):
            text = (ROOT / "scripts" / name).read_text(encoding="utf-8")
            self.assertNotIn("01[016789]", text)
            self.assertNotIn("PRIVATE KEY", text)
            runner = load(ROOT / "scripts" / name)
            # A runner sends out: it does not pass an invented value over, as the guard does.
            self.assertEqual(runner._scan_string("010-" + "0000-0000"), "kr_mobile")
            self.assertEqual(runner.SECRET_FORMS, forms.SECRET_FORMS)


if __name__ == "__main__":
    unittest.main()
