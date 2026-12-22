import copy
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-schema-design.py")
REPO = Path(__file__).resolve().parent.parent
CLASSES = ["no_description", "string_key", "unreferenced_type", "single_property_action", "vague_name"]
GIT_ENV = {
    "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
    "HOME": "/nonexistent",
    "GIT_CONFIG_GLOBAL": os.devnull,
    "GIT_CONFIG_NOSYSTEM": "1",
}


def prop(kind="string", described=True):
    out = {"type": kind, "required": False}
    if described:
        out["description"] = "A described property."
    return out


def ref(target, described=True):
    return prop({"ref": target}, described)


def base_schema():
    """One offender in each class: box.note, box.crate_id, orphan, rename_box, save_info."""
    return {
        "format": "ontology-schema/v1",
        "domain": "fixture",
        "value_types": {"key_text": {"base": "string"}, "count": {"base": "integer"}},
        "object_types": {
            "box": {"properties": {
                "label": prop(),
                "crate_id": prop(),
                "lid": ref("lid"),
                "note": prop(described=False),
            }},
            "crate": {"properties": {"box": ref("box"), "tags": prop({"array": {"ref": "tag"}})}},
            "lid": {"properties": {"size": prop("integer")}},
            "tag": {"properties": {"title": prop()}},
            "orphan": {"properties": {"size": prop("integer")}},
        },
        "link_types": {},
        "action_types": {
            "add_crate": {"parameters": {}, "rules": [{"create_object": "crate", "set": {"box": "$box"}}]},
            "rename_box": {"parameters": {}, "rules": [{"modify_object": "box", "set": {"label": "$label"}}]},
            "save_info": {"parameters": {}, "rules": [
                {"create_object": "tag", "set": {"title": "$title"}},
                {"create_object": "lid", "set": {"size": 1}},
            ]},
        },
        "functions": {},
        "views": {"boxes": {"object_type": "box", "columns": []}},
    }


BASE_DEBT = {
    "no_description": ["box.note"],
    "string_key": ["box.crate_id"],
    "unreferenced_type": ["orphan"],
    "single_property_action": ["rename_box"],
    "vague_name": ["save_info"],
}


class CheckSchemaDesignTest(unittest.TestCase):
    def make(self, schema=None, debt=None, waivers=None, date=None, raw_debt=None):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        root = Path(tmp.name)
        (root / "ontology").mkdir()
        (root / "ci").mkdir()
        (root / "ontology/work.schema.json").write_text(json.dumps(schema if schema is not None else base_schema()))
        if raw_debt is None:
            raw_debt = json.dumps({"debt": BASE_DEBT if debt is None else debt, "waivers": waivers or []})
        (root / "ci/schema-design-debt.json").write_text(raw_debt)
        if date:
            self.git(root, "init", "-q")
            self.git(root, "add", ".")
            self.git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "x",
                     date=date)
        return root

    def git(self, root, *args, date=None):
        env = dict(GIT_ENV)
        if date:
            env["GIT_COMMITTER_DATE"] = date
            env["GIT_AUTHOR_DATE"] = date
        subprocess.run(["git", "-C", str(root), *args], check=True, capture_output=True, env=env)

    def run_in(self, root, *extra):
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *extra, str(root)], capture_output=True,
                              text=True, env=GIT_ENV)
        return done.returncode, done.stdout.splitlines(), done.stderr

    def run_args(self, *args):
        done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), *args], capture_output=True, text=True,
                              env=GIT_ENV, cwd=str(REPO))
        return done.returncode, done.stdout.splitlines(), done.stderr

    def with_schema(self, change):
        schema = copy.deepcopy(base_schema())
        change(schema)
        return schema

    def test_the_schema_of_this_repository_passes_with_its_debt(self):
        code, lines, err = self.run_in(REPO)
        self.assertEqual((code, err), (0, ""), lines)
        self.assertEqual([line.split()[0] for line in lines[:5]], CLASSES)
        self.assertRegex(lines[-1], r"^schema-design: [0-9]+ offenders, [0-9]+ debt, 0 waived, 0 errors$")

    def test_each_class_finds_its_offender_and_the_debt_holds_them(self):
        code, lines, err = self.run_in(self.make())
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(lines, [
            "no_description 1 debt 1 waived 0",
            "string_key 1 debt 1 waived 0",
            "unreferenced_type 1 debt 1 waived 0",
            "single_property_action 1 debt 1 waived 0",
            "vague_name 1 debt 1 waived 0",
            "schema-design: 5 offenders, 5 debt, 0 waived, 0 errors",
        ])

    def test_one_more_undescribed_property_fails_and_is_named(self):
        schema = self.with_schema(lambda s: s["object_types"]["tag"]["properties"].update(extra=prop(described=False)))
        code, lines, _ = self.run_in(self.make(schema))
        self.assertEqual(code, 1)
        self.assertEqual(lines[0], "no_description 2 debt 1 waived 0")
        self.assertIn("offender no_description tag.extra", lines)
        self.assertEqual(lines[-1], "schema-design: 6 offenders, 5 debt, 0 waived, 0 errors")

    def test_a_description_of_blanks_is_none_and_parameters_are_not_properties(self):
        def change(s):
            s["object_types"]["tag"]["properties"]["blank"] = dict(prop(), description="  ")
            s["action_types"]["add_crate"]["parameters"]["p"] = prop(described=False)
        code, lines, _ = self.run_in(self.make(self.with_schema(change)))
        self.assertEqual(code, 1)
        self.assertEqual([l for l in lines if l.startswith("offender")], ["offender no_description tag.blank"])

    def test_stale_and_duplicate_debt_names_are_errors(self):
        debt = copy.deepcopy(BASE_DEBT)
        debt["no_description"] = ["box.note", "box.note", "box.gone"]
        code, lines, _ = self.run_in(self.make(debt=debt))
        self.assertEqual(code, 1)
        self.assertIn("error duplicate debt no_description box.note", lines)
        self.assertIn("error stale debt no_description box.gone", lines)
        self.assertEqual(lines[-1], "schema-design: 5 offenders, 5 debt, 0 waived, 2 errors")

    def test_string_key_counts_a_string_value_type_and_the_three_forms_but_no_reference(self):
        def change(s):
            props = s["object_types"]["tag"]["properties"]
            props["lid"] = prop({"value_type": "key_text"})
            props["crate_key"] = prop()
            props["tag"] = prop({"value_type": "count"})
            props["box_id"] = ref("box")
            props["crate_name"] = prop()
            props["lid_ids"] = prop()
        code, lines, _ = self.run_in(self.make(self.with_schema(change)))
        self.assertEqual(code, 1)
        self.assertEqual([l for l in lines if l.startswith("offender string_key")],
                         ["offender string_key tag.lid", "offender string_key tag.crate_key"])

    def test_unreferenced_type_counts_each_way_of_naming_and_whole_words_only(self):
        def change(s):
            for name in ("by_link", "by_view", "by_rule", "by_clear", "by_text", "by_part", "alone"):
                s["object_types"][name] = {"properties": {"size": prop("integer")}}
            s["link_types"]["l"] = {"from": "by_link", "to": "lid", "via": "x"}
            s["views"]["v"] = {"object_type": "by_view", "columns": []}
            s["action_types"]["a"] = {"parameters": {}, "rules": [{"delete_object": "by_rule"},
                                                                  {"clear_reference": {"object_type": "by_clear",
                                                                                       "property": "x"}}]}
            s["functions"]["f"] = {"description": "Lists the by_text of a unit.", "program": "p"}
            s["functions"]["g"] = {"description": "Lists the by_part_two and xby_part of a unit.", "program": "p"}
        code, lines, _ = self.run_in(self.make(self.with_schema(change)))
        self.assertEqual(code, 1)
        self.assertEqual([l for l in lines if l.startswith("offender")],
                         ["offender unreferenced_type by_part", "offender unreferenced_type alone"])

    def test_single_property_action_counts_a_lone_clear_and_a_targeted_modify_only(self):
        def change(s):
            rules = {
                "one_clear": [{"clear_reference": {"object_type": "box", "property": "lid"}}],
                "one_target": [{"modify_object": "box", "target": "$box", "set": {"label": "$l"}}],
                "two_props": [{"modify_object": "box", "set": {"label": "$l", "note": "$n"}}],
                "two_rules": [{"modify_object": "box", "set": {"label": "$l"}},
                              {"modify_object": "lid", "set": {"size": 1}}],
                "creates": [{"create_object": "tag", "set": {"title": "$t"}}],
                "upserts": [{"create_or_modify_object": "tag", "set": {"title": "$t"}}],
                "clear_and_set": [{"clear_reference": {"object_type": "box", "property": "lid"}},
                                  {"modify_object": "box", "set": {"label": "$l"}}],
            }
            for name, rule in rules.items():
                s["action_types"][name] = {"parameters": {}, "rules": rule}
        code, lines, _ = self.run_in(self.make(self.with_schema(change)))
        self.assertEqual(code, 1)
        self.assertEqual([l for l in lines if l.startswith("offender")],
                         ["offender single_property_action one_clear", "offender single_property_action one_target"])

    def test_vague_name_takes_the_whole_name_or_the_last_word_of_a_type_a_property_and_an_action(self):
        def change(s):
            s["object_types"]["record"] = {"properties": {"size": prop("integer")}}
            s["object_types"]["tag"]["properties"]["raw_data"] = prop()
            s["object_types"]["tag"]["properties"]["info"] = prop()
            s["object_types"]["tag"]["properties"]["data_sheet"] = prop()
            s["object_types"]["tag"]["properties"]["metadata"] = prop()
            s["action_types"]["stuff"] = {"parameters": {}, "rules": [{"create_object": "record", "set": {}}]}
            s["action_types"]["junk_object"] = {"parameters": {}, "rules": [{"create_object": "record", "set": {}}]}
        code, lines, _ = self.run_in(self.make(self.with_schema(change)))
        self.assertEqual(code, 1)
        self.assertEqual([l for l in lines if l.startswith("offender vague_name")], [
            "offender vague_name record", "offender vague_name tag.raw_data", "offender vague_name tag.info",
            "offender vague_name stuff", "offender vague_name junk_object"])

    def test_at_most_twenty_offenders_of_a_class_are_listed(self):
        def change(s):
            for i in range(25):
                s["object_types"]["tag"]["properties"]["p%02d" % i] = prop(described=False)
        code, lines, _ = self.run_in(self.make(self.with_schema(change)))
        self.assertEqual(code, 1)
        self.assertEqual(lines[0], "no_description 26 debt 1 waived 0")
        self.assertEqual(len([l for l in lines if l.startswith("offender no_description")]), 20)

    def waiver(self, name="tag.extra", until="2026-12-20", **more):
        out = {"class": "no_description", "name": name, "reason": "Pending the schema proposal.", "owner": "lead",
               "until": until}
        out.update(more)
        return out

    def extra_schema(self, count=1):
        def change(s):
            for i in range(count):
                s["object_types"]["tag"]["properties"]["extra" if i == 0 else "extra%d" % i] = prop(described=False)
        return self.with_schema(change)

    def test_a_valid_waiver_holds_the_offender_with_the_date_of_head_not_the_clock(self):
        root = self.make(self.extra_schema(), waivers=[self.waiver(until="2026-12-31")], date="2026-12-01T23:30:00-05:00")
        code, lines, err = self.run_in(root)
        self.assertEqual((code, err), (0, ""))
        self.assertEqual(lines[0], "no_description 2 debt 1 waived 1")
        self.assertEqual(lines[-1], "schema-design: 6 offenders, 5 debt, 1 waived, 0 errors")

    def test_a_waiver_past_its_until_or_beyond_thirty_days_is_an_error(self):
        date = "2026-12-01T12:00:00+00:00"
        for until, ok in (("2026-12-01", True), ("2026-11-30", False), ("2026-12-31", True), ("2027-01-01", False)):
            code, lines, _ = self.run_in(self.make(self.extra_schema(), waivers=[self.waiver(until=until)], date=date))
            self.assertEqual(code, 0 if ok else 1, (until, lines))
            self.assertEqual(lines[-1].endswith(" 0 errors"), ok, (until, lines))

    def test_a_sixth_waiver_is_an_error(self):
        names = ["tag.extra"] + ["tag.extra%d" % i for i in range(1, 6)]
        waivers = [self.waiver(name=n) for n in names]
        code, lines, _ = self.run_in(self.make(self.extra_schema(5), waivers=waivers[:5], date="2026-12-01T12:00:00+00:00"))
        self.assertEqual(code, 0, lines)
        code, lines, _ = self.run_in(self.make(self.extra_schema(6), waivers=waivers, date="2026-12-01T12:00:00+00:00"))
        self.assertEqual(code, 1)
        self.assertIn("error 6 waivers, at most 5", lines)
        self.assertEqual(lines[-1], "schema-design: 11 offenders, 5 debt, 6 waived, 1 errors")

    def test_a_waiver_must_name_an_offender_outside_debt_and_say_why_who_and_until_when(self):
        date = "2026-12-01T12:00:00+00:00"
        cases = [
            (self.waiver(name="tag.title"), "no offender"),
            (self.waiver(name="box.note"), "also in debt"),
            (dict(self.waiver(), **{"class": "no_such_class"}), "no offender"),
            ({k: v for k, v in self.waiver().items() if k != "reason"}, "has no reason"),
            (self.waiver(owner=""), "has no owner"),
            ({k: v for k, v in self.waiver().items() if k != "until"}, "has no until"),
            (self.waiver(until="2026-12-5"), "not a date"),
            (self.waiver(until="2026-02-30"), "not a date"),
        ]
        for waiver, what in cases:
            code, lines, _ = self.run_in(self.make(self.extra_schema(), waivers=[waiver], date=date))
            self.assertEqual(code, 1, (waiver, lines))
            self.assertTrue(any(l.startswith("error ") and what in l for l in lines), (waiver, lines))

    def test_the_unreadable_cases_exit_two(self):
        root = self.make()
        (root / "ontology/work.schema.json").write_text("{")
        self.assertEqual(self.run_in(root)[0], 2)
        root = self.make()
        (root / "ontology/work.schema.json").unlink()
        self.assertEqual(self.run_in(root)[0], 2)
        for raw in ("[]", "{", '{"debt": []}', '{"debt": {"made_up": []}}', '{"debt": {"vague_name": [1]}}',
                    '{"debt": {}, "waivers": {}}', '{"debt": {}, "waivers": [1]}',
                    '{"debt": {}, "waivers": [{"class": 1, "name": "x"}]}'):
            self.assertEqual(self.run_in(self.make(raw_debt=raw))[0], 2, raw)
        root = self.make()
        (root / "ci/schema-design-debt.json").unlink()
        self.assertEqual(self.run_in(root)[0], 2)

    def test_a_waiver_without_a_readable_head_date_exits_two_and_no_waiver_needs_none(self):
        root = self.make(self.extra_schema(), waivers=[self.waiver()])
        self.assertEqual(self.run_in(root)[0], 2)
        self.assertEqual(self.run_in(self.make())[0], 0)

    def test_it_writes_nothing(self):
        root = self.make(self.extra_schema(), waivers=[self.waiver()], date="2026-12-01T12:00:00+00:00")
        before = sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if ".git/" not in p.as_posix() + "/")
        self.run_in(root)
        after = sorted(p.relative_to(root).as_posix() for p in root.rglob("*") if ".git/" not in p.as_posix() + "/")
        self.assertEqual(before, after)

    def test_schema_option_checks_a_clean_schema_without_a_debt_file(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        clean = {
            "format": "ontology-schema/v1",
            "domain": "clean",
            "object_types": {
                "box": {"properties": {"label": prop(), "lid": ref("lid")}},
                "lid": {"properties": {"size": prop("integer")}},
            },
            "action_types": {
                "create_box": {"parameters": {}, "rules": [{"create_object": "box", "set": {"label": "$l"}}]},
            },
        }
        path = Path(tmp.name) / "clean.schema.json"
        path.write_text(json.dumps(clean), encoding="utf-8")
        code, lines, err = self.run_args("--schema", str(path))
        self.assertEqual((code, err), (0, ""), lines)
        self.assertEqual(lines[-1], "schema-design: 0 offenders, 0 debt, 0 waived, 0 errors")

    def test_schema_option_checks_corpus_schema_cleanly(self):
        code, lines, err = self.run_args("--schema", "ontology/corpus.schema.json")
        self.assertEqual((code, err), (0, ""), lines)
        self.assertEqual(lines[-1], "schema-design: 0 offenders, 0 debt, 0 waived, 0 errors")

    def test_schema_option_ignores_debt_and_fails_on_offenders(self):
        root = self.make()
        code, lines, err = self.run_in(root, "--schema", "ontology/work.schema.json")
        self.assertEqual((code, err), (1, ""))
        self.assertEqual(lines[-1], "schema-design: 5 offenders, 0 debt, 0 waived, 0 errors")

    def test_schema_option_usage_and_unreadable_exit_two(self):
        for args in (("--schema",), ("--schema=",), ("--unknown",), ("--schema", "a", "--schema", "b")):
            code, _, err = self.run_args(*args)
            self.assertEqual(code, 2, (args, err))
        code, _, err = self.run_args("--schema", "/nonexistent/missing.schema.json")
        self.assertEqual(code, 2, err)

    def test_max_debt_ratchet_passes_at_cap_and_fails_below(self):
        listed = json.loads((Path(REPO) / "ci" / "schema-design-debt.json").read_text(encoding="utf-8"))["debt"]
        debt = sum(len(names) for names in listed.values())
        code, lines, err = self.run_in(REPO, "--max-debt", str(debt))
        self.assertEqual((code, err), (0, ""), lines)
        code, lines, err = self.run_in(REPO, "--max-debt=%d" % (debt - 1))
        self.assertEqual((code, err), (1, ""), lines)
        self.assertIn("error debt %d exceeds max %d" % (debt, debt - 1), lines)

    def test_max_debt_invalid_exits_two(self):
        for args in (("--max-debt",), ("--max-debt=-1",), ("--max-debt", "abc"), ("--max-debt", "1", "--max-debt", "2")):
            code, _, err = self.run_args(*args)
            self.assertEqual(code, 2, (args, err))

    def test_base_debt_file_allows_shrinking_and_rejects_new_debt(self):
        base = copy.deepcopy(BASE_DEBT)
        root = self.make(debt=base)
        base_file = root / "base-debt.json"
        base_file.write_text(json.dumps({"debt": base, "waivers": []}), encoding="utf-8")
        # Same debt passes
        code, lines, err = self.run_in(root, "--base-debt", str(base_file))
        self.assertEqual((code, err), (0, ""), lines)
        # New offender added to debt fails ratchet
        schema = self.with_schema(lambda s: s["object_types"]["tag"]["properties"].update(extra=prop(described=False)))
        grown = copy.deepcopy(BASE_DEBT)
        grown["no_description"].append("tag.extra")
        root2 = self.make(schema=schema, debt=grown)
        base_file2 = root2 / "base-debt.json"
        base_file2.write_text(json.dumps({"debt": base, "waivers": []}), encoding="utf-8")
        code, lines, err = self.run_in(root2, "--base-debt", str(base_file2))
        self.assertEqual((code, err), (1, ""), lines)
        self.assertIn("error new debt no_description tag.extra", lines)

    def test_base_debt_git_ref_ratchet(self):
        root = self.make(date="2026-12-01T12:00:00+00:00")
        # Commit 2 adds tag.extra as debt -> fails against HEAD~1
        schema = self.with_schema(lambda s: s["object_types"]["tag"]["properties"].update(extra=prop(described=False)))
        grown = copy.deepcopy(BASE_DEBT)
        grown["no_description"].append("tag.extra")
        (root / "ontology/work.schema.json").write_text(json.dumps(schema), encoding="utf-8")
        (root / "ci/schema-design-debt.json").write_text(json.dumps({"debt": grown, "waivers": []}), encoding="utf-8")
        self.git(root, "add", ".")
        self.git(root, "-c", "user.name=t", "-c", "user.email=t@example.invalid", "commit", "-q", "-m", "grow",
                 date="2026-12-02T12:00:00+00:00")
        code, lines, err = self.run_in(root, "--base-debt", "HEAD~1")
        self.assertEqual((code, err), (1, ""), lines)
        self.assertIn("error new debt no_description tag.extra", lines)
        # Missing git ref exits 2
        code, _, err = self.run_in(root, "--base-debt", "no_such_ref")
        self.assertEqual(code, 2, err)


if __name__ == "__main__":
    unittest.main()
