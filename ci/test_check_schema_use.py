import json
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-schema-use.py")
REPO = Path(__file__).resolve().parent.parent
FIXTURE = Path(__file__).resolve().parent / "fixtures" / "schema-use"


def run(root):
    return subprocess.run(
        [sys.executable, "-I", "-B", str(SCRIPT), str(root)],
        capture_output=True,
        text=True,
    )


class CheckSchemaUseTest(unittest.TestCase):
    def make(self, actions, views, files, grants=()):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        schema = {"version": 1, "action_types": {a: {} for a in actions}, "views": {v: {} for v in views},
                  "grants": list(grants)}
        (root / "ontology").mkdir()
        (root / "ontology/work.schema.json").write_text(json.dumps(schema))
        for rel, content in files.items():
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)
        return root

    def test_every_name_found_passes(self):
        root = self.make(
            ["record_head", "open_finding", "define_kpi", "lift_hold", "set_hold"],
            ["units_live", "findings_open"],
            {
                "crates/ap/src/unit.rs": 'store::apply(s, "record_head", p);\n',
                "content/USE.md": "| `define_kpi` | by hand |\n",
                "deploy/units.sh": "ont render units_live\n",
                "scripts/x.sh": "echo findings_open lift_hold\n",
                "ontology/migrate": "action_type='set_hold'\n",
                "crates/ap/src/gen.rs": "work::actions::OpenFinding { finding }\n",
            },
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, "", ""))

    def test_unused_names_are_printed_in_schema_order_and_fail(self):
        root = self.make(
            ["close_unit", "record_head", "set_order"],
            ["kpi_board", "units_live"],
            {"crates/ap/src/unit.rs": "record_head units_live\n"},
        )
        done = run(root)
        self.assertEqual(done.returncode, 1)
        self.assertEqual(done.stdout, "unused action close_unit\nunused action set_order\nunused view kpi_board\n")

    def test_a_name_inside_a_longer_word_is_not_a_use(self):
        root = self.make(
            ["close_unit", "record_use"],
            ["lead_state"],
            {"crates/ap/src/unit.rs": "close_unit_review record_used CloseUnitReview lead_state_old\n"},
        )
        done = run(root)
        self.assertEqual(done.returncode, 1)
        self.assertEqual(done.stdout, "unused action close_unit\nunused action record_use\nunused view lead_state\n")

    def test_a_view_is_not_found_by_a_type_name(self):
        root = self.make([], ["kpi_board"], {"crates/ap/src/x.rs": "KpiBoard\n"})
        self.assertEqual(run(root).stdout, "unused view kpi_board\n")

    def test_places_outside_the_searched_ones_do_not_count(self):
        root = self.make(
            ["close_unit"],
            [],
            {
                "crates/ap/tests/unit.rs": "close_unit\n",
                "ontology/rehearsal.sh": "close_unit\n",
                "ontology/README.md": "close_unit\n",
                "evals/run": "close_unit\n",
                "specs/ap/sample.md": "close_unit\n",
            },
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (1, "unused action close_unit\n"))

    @staticmethod
    def grant(role, functions):
        g = {"principal": "agent", "scope": {}, "read": [], "derive": [], "actions": [], "functions": functions}
        if role is not None:
            g["role"] = role
        return g

    def test_ungranted_fn_in_a_frame_and_in_content_is_printed_and_fails(self):
        root = self.make(
            [],
            [],
            {
                "crates/ap/src/unit/frames/implementer.md": "## How you work\n\n- `echo '{}' | ap fn route`, then `ap fn clause`.\n",
                "crates/ap/src/unit/frames/writer.md": "- ask `ap fn cost`\n",
                "content/skills/x/SKILL.md": "line one\nline two\nrun ap fn flow_of_day < in.json\n",
                "content/AGENTS.md": "nothing here\n",
            },
            [
                self.grant(None, ["route"]),
                self.grant("lead", ["route", "clause", "cost", "flow_of_day"]),
                self.grant("implementer", []),
                self.grant("verifier", []),
            ],
        )
        done = run(root)
        self.assertEqual(done.returncode, 1)
        self.assertEqual(
            done.stdout,
            "ungranted_fn crates/ap/src/unit/frames/implementer.md:3 route\n"
            "ungranted_fn crates/ap/src/unit/frames/implementer.md:3 clause\n"
            "ungranted_fn crates/ap/src/unit/frames/writer.md:1 cost\n"
            "ungranted_fn content/skills/x/SKILL.md:3 flow_of_day\n",
        )

    def test_ungranted_fn_a_name_in_any_stage_grant_passes(self):
        root = self.make(
            [],
            [],
            {
                "crates/ap/src/unit/frames/implementer.md": "ap fn route\n",
                "crates/ap/src/unit/frames/reviewer.md": "ap fn clause\n",
                "content/USE.md": "`ap fn horizon`\n",
            },
            [
                self.grant("writer", ["route"]),
                self.grant("fixer", ["clause"]),
                self.grant("reviewer", ["horizon"]),
            ],
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout, done.stderr), (0, "", ""))

    def test_ungranted_fn_only_frames_and_content_are_read(self):
        root = self.make(
            [],
            [],
            {
                "crates/ap/src/door.rs": "ap fn route\n",
                "crates/ap/src/unit/frames/sub/x.md": "ap fn route\n",
                "crates/ap/src/unit/frames/notes.txt": "ap fn route\n",
                "crates/ap/README.md": "ap fn route\n",
                "specs/ap/door.md": "ap fn route\n",
                "scripts/x.sh": "ap fn route\n",
            },
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (0, ""))

    def test_ungranted_fn_only_a_name_of_the_form_counts(self):
        root = self.make(
            [],
            [],
            {"content/X.md": "`ap fn <name>` and `ap fn --help`, `ap fn`, map fn route, ap fn Route, ap fn route\n"},
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (1, "ungranted_fn content/X.md:1 route\n"))

    def fixture(self, allow=None):
        """A temporary copy of the fixture tree, with ci/schema-use-allow.txt when allow is given."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name) / "r"
        shutil.copytree(FIXTURE, root)
        if allow is not None:
            (root / "ci").mkdir()
            (root / "ci/schema-use-allow.txt").write_text(allow)
        return root

    def consumers(self, schema, files):
        """A temporary tree of the given schema and files."""
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "ontology").mkdir()
        (root / "ontology/work.schema.json").write_text(json.dumps(schema))
        for rel, content in files.items():
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)
        return root

    def test_missing_a_removed_action_is_named_in_a_frame_an_eval_and_a_spec(self):
        done = run(self.fixture())
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "missing action crates/ap/src/unit/frames/implementer.md:3 close_unit\n"
                "missing action evals/suite/cases.json:4 close_unit\n"
                "missing action specs/ap/sample.md:2 close_unit\n",
            ),
        )

    def test_missing_the_allow_file_silences_a_kept_name_and_prints_a_stale_entry(self):
        kept = "# names kept by the fixture\n\naction close_unit kept by the fixture\n"
        done = run(self.fixture(kept))
        self.assertEqual((done.returncode, done.stdout), (0, ""))
        done = run(self.fixture(kept + "object_type unit held by the schema\nfunction gone used by no file\n"))
        self.assertEqual(
            (done.returncode, done.stdout),
            (1, "stale_allow object_type unit\nstale_allow function gone\n"),
        )

    def test_missing_a_malformed_allow_line_is_printed(self):
        allow = (
            "action close_unit kept\n"
            "function cost_left\n"
            "view kpi_board a view is no kind\n"
            "action Close_unit not a name\n"
            "action close_unit kept twice\n"
            "function cost_left  \n"
        )
        done = run(self.fixture(allow))
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "bad_allow ci/schema-use-allow.txt:2\n"
                "bad_allow ci/schema-use-allow.txt:3\n"
                "bad_allow ci/schema-use-allow.txt:4\n"
                "bad_allow ci/schema-use-allow.txt:5\n"
                "bad_allow ci/schema-use-allow.txt:6\n",
            ),
        )

    def test_missing_fn_form_ap_fn_and_ont_fn_in_frames_content_evals_and_specs(self):
        schema = {"version": 1, "action_types": {}, "views": {}, "functions": {"cost": {}},
                  "grants": [self.grant("implementer", ["cost"])]}
        root = self.consumers(
            schema,
            {
                "crates/ap/src/unit/frames/implementer.md": "ap fn cost, ap fn gone and `ont fn gone`\n",
                "content/AGENTS.md": "one\nont fn left, map fn other, ap fn Gone, ap fn <name>\n",
                "evals/run": "ap fn gone\n",
                "specs/ap/x.md": "`ont fn gone` or ap fn cost, then ont fn spec_left\n",
                "crates/ap/src/door.rs": "ap fn rust_left\n",
                "scripts/x.sh": "ont fn script_left\n",
            },
        )
        done = run(root)
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "ungranted_fn crates/ap/src/unit/frames/implementer.md:1 gone\n"
                "missing function crates/ap/src/unit/frames/implementer.md:1 gone\n"
                "missing function content/AGENTS.md:2 left\n"
                "missing function evals/run:1 gone\n"
                "missing function specs/ap/x.md:1 gone\n"
                "missing function specs/ap/x.md:1 spec_left\n",
            ),
        )

    def test_missing_json_form_action_type_and_object_type_but_not_type(self):
        schema = {"version": 1, "action_types": {}, "object_types": {"unit": {}}, "views": {}}
        root = self.consumers(
            schema,
            {
                "crates/ap/src/unit/frames/reviewer.md": '{"object_type": "frame_left"}\n',
                "content/x.py": 'object_type="py_left"\nd.get("object_type") == "py_left"\n',
                "deploy/x.json": '{"action_type": "deploy_left"}\n',
                "evals/a.json": (
                    '{"action_type": "close_unit", "object_type": "unit"}\n'
                    '{"type": "ephemeral", "object_type" :  "lesson"}\n'
                    '{"action_type": "<type>", "object_type": "Unit", "type": "object"}\n'
                    '{"action_type": name, "object_type": "a\\"b", "action_type": 3}\n'
                ),
                "specs/s.md": '`{"action_type":"spec_left"}`\n',
            },
        )
        done = run(root)
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "missing object_type crates/ap/src/unit/frames/reviewer.md:1 frame_left\n"
                "missing action evals/a.json:1 close_unit\n"
                "missing object_type evals/a.json:2 lesson\n"
                "missing action specs/s.md:1 spec_left\n",
            ),
        )

    def test_missing_spec_form_a_backticked_name_next_to_action_function_or_type(self):
        schema = {"version": 1, "action_types": {"open_unit": {}}, "object_types": {"unit": {}},
                  "functions": {"cost": {}}, "views": {}}
        root = self.consumers(
            schema,
            {
                "specs/ap/x.md": (
                    "The actions `a1`, `a2`, and `a3` or `a4` apply, as the action `open_unit`.\n"
                    "Functions `f1` and `f2`, or `cost`; the Action types `a5`, or `a6`.\n"
                    "The object types `o1` and `unit`; Types `o2`.\n"
                    "`a7` action, `f3` functions, `o3` type and `o4` object types.\n"
                    "Not read: the value type `v1`, link types `l1`, the Interface type `i1`, a bare x1, action: `x2`,"
                    " an object action `x3`, a value function `x4`, `x5` value type, `x6` link types, `x7`.\n"
                    "The action `a8`, the action `a8` and `a8` action.\n"
                ),
                "content/x.md": "The action `c1`, and open_unit by hand.\n",
                "evals/y.md": "The function `e1` and `e2` type.\n",
            },
        )
        done = run(root)
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "missing action specs/ap/x.md:1 a1\n"
                "missing action specs/ap/x.md:1 a2\n"
                "missing action specs/ap/x.md:1 a3\n"
                "missing action specs/ap/x.md:1 a4\n"
                "missing function specs/ap/x.md:2 f1\n"
                "missing function specs/ap/x.md:2 f2\n"
                "missing action specs/ap/x.md:2 a5\n"
                "missing action specs/ap/x.md:2 a6\n"
                "missing object_type specs/ap/x.md:3 o1\n"
                "missing object_type specs/ap/x.md:3 o2\n"
                "missing action specs/ap/x.md:4 a7\n"
                "missing function specs/ap/x.md:4 f3\n"
                "missing object_type specs/ap/x.md:4 o3\n"
                "missing object_type specs/ap/x.md:4 o4\n"
                "missing action specs/ap/x.md:6 a8\n",
            ),
        )

    def test_missing_a_schema_without_a_kind_checks_nothing_of_it(self):
        files = {
            "specs/x.md": "The action `a`, the function `f`, the type `t` and `ont fn g`.\n",
            "evals/x.json": '{"action_type": "a", "object_type": "t"}\n',
        }
        root = self.consumers({"version": 1, "views": {}}, files)
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (0, ""))
        (root / "ci").mkdir()
        (root / "ci/schema-use-allow.txt").write_text("action a kept\nfunction g kept\nfunction nowhere used by none\n")
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (1, "stale_allow function nowhere\n"))

    def test_content_line_with_unknown_ont_fn_fails(self):
        schema = {"version": 1, "action_types": {}, "views": {}, "functions": {"cost": {}}}
        root = self.consumers(
            schema,
            {
                "content/runtime-references/ONTOLOGY-USE.md": "Use `ont fn cost` or `ont fn no_such_fn`.\n",
                "content/skills/lead/SKILL.md": "Measure via `ont fn missing_fn`.\n",
            },
        )
        done = run(root)
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "missing function content/runtime-references/ONTOLOGY-USE.md:1 no_such_fn\n"
                "missing function content/skills/lead/SKILL.md:1 missing_fn\n",
            ),
        )

    def test_missing_draft_rule_in_specs_is_not_reported_until_active(self):
        schema = {"version": 1, "action_types": {}, "object_types": {}, "functions": {}, "views": {}}
        draft_text = (
            "- R970 [draft]: The action `record_sample` writes object type `sample_item` and `ont fn sql_sample` reads it.\n"
            "  It also calls action `record_more`,\n"
            "\n"
            "  and after a blank line still names object type `sample_more`.\n"
            "\n"
            "The paragraph after names action `after_para`.\n"
            "- R971: Active rule with action `next_rule`.\n"
            "- R972 [draft]: Draft before heading uses action `before_head`.\n"
            "## Next\n"
            "Heading body names action `after_head`.\n"
            "- R973 [draft]: Draft before item uses action `before_item`.\n"
            "- Plain item names action `plain_item`.\n"
            "- R974 [DRAFT]: Misspelled draft names action `upper_draft`.\n"
            "  - R975 [draft]: Indented draft names action `indented_draft`.\n"
            "* R976 [draft]: Star draft names action `star_draft`.\n"
            "- R977 (draft): Paren draft names action `paren_draft`.\n"
        )
        root = self.consumers(
            schema,
            {
                "specs/ap/sample.md": draft_text,
                "specs/ap/active.md": (
                    "- R970: The action `record_sample` writes object type `sample_item` and `ont fn sql_sample` reads it.\n"
                ),
                "specs/ap/not_md.txt": "- R980 [draft]: The action `txt_draft`.\n",
                "content/draft.md": "- R981 [draft]: `ont fn content_draft`.\n",
                "evals/draft.md": "- R982 [draft]: `ont fn eval_draft`.\n",
            },
        )
        done = run(root)
        self.assertEqual(
            (done.returncode, done.stdout),
            (
                1,
                "missing function content/draft.md:1 content_draft\n"
                "missing function evals/draft.md:1 eval_draft\n"
                "missing action specs/ap/active.md:1 record_sample\n"
                "missing object_type specs/ap/active.md:1 sample_item\n"
                "missing function specs/ap/active.md:1 sql_sample\n"
                "missing action specs/ap/not_md.txt:1 txt_draft\n"
                "missing action specs/ap/sample.md:6 after_para\n"
                "missing action specs/ap/sample.md:7 next_rule\n"
                "missing action specs/ap/sample.md:10 after_head\n"
                "missing action specs/ap/sample.md:12 plain_item\n"
                "missing action specs/ap/sample.md:13 upper_draft\n"
                "missing action specs/ap/sample.md:14 indented_draft\n"
                "missing action specs/ap/sample.md:15 star_draft\n"
                "missing action specs/ap/sample.md:16 paren_draft\n",
            ),
        )

    def test_missing_draft_rule_alone_passes_and_keeps_allow_entry_used(self):
        schema = {"version": 1, "action_types": {}, "object_types": {}, "functions": {}, "views": {}}
        root = self.consumers(
            schema,
            {
                "specs/ap/sample.md": (
                    "- R970 [draft]: The action `record_sample` writes object type `sample_item`"
                    " and `ont fn sql_sample` reads it.\n"
                    "  Continuation names function `sql_cont`.\n"
                ),
            },
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (0, ""))
        (root / "ci").mkdir()
        (root / "ci/schema-use-allow.txt").write_text(
            "action record_sample kept for draft\n"
            "function never_named used by none\n"
        )
        done = run(root)
        self.assertEqual((done.returncode, done.stdout), (1, "stale_allow function never_named\n"))

    def test_the_repository_passes(self):
        done = run(REPO)
        self.assertEqual((done.returncode, done.stdout), (0, ""))


if __name__ == "__main__":
    unittest.main()
