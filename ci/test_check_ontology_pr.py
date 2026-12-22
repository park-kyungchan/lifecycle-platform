# spec: specs/ap/ci.md#R16
import hashlib
import json
import os
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-ontology-pr.py")
SCHEMA = b'{"domain": "work", "version": 2}\n'
HEADER = "| what | name | result | base | candidate |"
SEPARATOR = "| --- | --- | --- | --- | --- |"
ROW = "| plan | /x | added | 0 heads |  |"
OLD = "0" * 64


def last(digest=hashlib.sha256(SCHEMA).hexdigest(), errors=0, rows=1, state="complete"):
    return "ontology-try: %s; candidate work@2 sha256 %s; rows %d; plan changes 1; differences 3; errors %d" % (state, digest, rows, errors)


def table(*args, rows=1, **values):
    return [HEADER, SEPARATOR, *[ROW] * rows, "", last(*args, rows=rows, **values)]


def schema_bytes(data):
    return (json.dumps(data, indent=2) + "\n").encode("utf-8")


def table_for(data, rows=1, errors=0, state="complete"):
    digest = hashlib.sha256(data).hexdigest()
    return table(digest=digest, rows=rows, errors=errors, state=state)


class CheckOntologyPrTest(unittest.TestCase):
    def check(self, *lines, schema=SCHEMA, base=None, base_ref=None, corpus=None, env_extra=None):
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            path = root_path / "work.schema.json"
            if schema is not None:
                path.write_bytes(schema)
            cmd = [sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--schema", str(path)]
            if base is not None:
                base_path = root_path / "base.schema.json"
                base_path.write_bytes(base)
                cmd.extend(["--base-schema", str(base_path)])
            if base_ref is not None:
                cmd.extend(["--base-ref", base_ref])
            if corpus is not None:
                cmd.extend(["--corpus", str(corpus)])
            env = dict(os.environ, PR_BODY="\n".join(lines))
            env.pop("BASE_SHA", None)
            if env_extra:
                env.update(env_extra)
            done = subprocess.run(cmd, capture_output=True, text=True, env=env)
        return done.returncode, done.stdout, done.stderr

    def refuses(self, code, *lines, **options):
        status, out, _ = self.check(*lines, **options)
        self.assertEqual(status, 1, out)
        self.assertIn("ontology-pr: %s: " % code, out)
        self.assertIn("run ontology/try", out)

    def test_the_table_of_this_schema_passes_with_its_differences(self):
        self.assertEqual(self.check("Adds a property.", "", *table(rows=3), "", "More text.")[:2], (0, "ontology-pr: ok\n"))
        self.assertEqual(self.check(*[line + "\r" for line in table()])[0], 0)
        self.assertEqual(self.check(HEADER, SEPARATOR, ROW, last())[0], 0)
        self.assertEqual(self.check(*table(OLD), "", *table())[0], 0)  # an older table may stay in the body

    def test_a_body_without_the_table_fails(self):
        for body in ([], ["construct: action_type", "reuse_check: none"], [last()]):
            self.refuses("table_missing", *body)

    def test_the_last_line_counts_only_directly_after_its_own_table(self):
        for body in ([*table(OLD), last()],  # an older table with the new last line
                     [*table(), last()],
                     [last(), HEADER, SEPARATOR, ROW],
                     [HEADER, SEPARATOR, ROW, "", "Some text.", "", last()],
                     [HEADER, SEPARATOR, ROW, "", ROW, "", last()]):
            self.refuses("table_missing", *body)

    def test_a_table_without_its_head_or_a_row_fails(self):
        for body in ([HEADER, last()], [HEADER, SEPARATOR, last(rows=0)], [HEADER, SEPARATOR, "", last(rows=0)], [HEADER, ROW, last()],
                     [HEADER, "", SEPARATOR, ROW, last()], [SEPARATOR, ROW, last()], [HEADER, SEPARATOR, "| one cell |", last()]):
            self.refuses("table_missing", *body)

    def test_a_table_that_lost_rows_fails(self):
        self.refuses("table_cut", HEADER, SEPARATOR, ROW, "", last(rows=2))

    def test_a_trial_that_did_not_end_fails(self):
        for body in ([HEADER, SEPARATOR, ROW], [*table()[:-1], last()[:-1]], [*table()[:-1], "see " + last()], table(state="incomplete"),
                     [*table(), *table(state="incomplete")]):
            self.refuses("trial_incomplete", *body)

    def test_the_table_of_another_schema_fails(self):
        self.refuses("another_schema", *table(), schema=SCHEMA + b" ")

    def test_errors_of_the_candidate_fail(self):
        self.refuses("candidate_errors", *table(errors=2))
        self.refuses("candidate_errors", *table(), *table(errors=1))  # the last trial of this schema counts

    def test_an_unreadable_schema_is_a_usage_error(self):
        self.assertEqual(self.check(*table(), schema=None)[0], 2)

    def test_change_class_authority_on_grants_and_ordinary_otherwise(self):
        base = {"version": 1, "grants": [{"role": "lead", "actions": ["a"]}], "action_types": {"note_a": {"rules": []}}}
        head_grant = {"version": 2, "grants": [{"role": "lead", "actions": ["a", "b"]}], "action_types": {"note_a": {"rules": []}}}
        raw = schema_bytes(head_grant)
        status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base))
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority", out)
        self.assertIn("grants", out)

        head_ordinary = {"version": 2, "grants": base["grants"], "action_types": {"note_a": {"description": "Edited.", "rules": []}}}
        raw = schema_bytes(head_ordinary)
        status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base))
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: ordinary\n", out)

    def test_change_class_authority_on_named_or_targeted_actions(self):
        for name in ("grant_owner_word", "lift_hold", "confirm_intent", "waive_criterion", "close_install", "prune_archive"):
            with self.subTest(action=name):
                base = {"version": 1, "grants": [], "action_types": {}}
                head = {"version": 2, "grants": [], "action_types": {name: {"rules": []}}}
                raw = schema_bytes(head)
                cite = f"- {name}: palantir/docs/foundry/action-types/overview.md:1-10"
                status, out, _ = self.check(cite, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 0, out)
                self.assertIn("ontology-pr: class: authority", out)
                self.assertIn(f"action:{name}", out)

        # Action whose name is neutral but whose rule edits an authority object type.
        base = {"version": 1, "grants": [], "action_types": {}}
        head = {"version": 2, "grants": [], "action_types": {"clear_flag": {"rules": [{"modify_object": "owner_word"}]}}}
        raw = schema_bytes(head)
        cite = "- clear_flag: palantir/docs/foundry/action-types/overview.md:1-5"
        status, out, _ = self.check(cite, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority", out)
        self.assertIn("action:clear_flag", out)

        # Removal of an authority action also counts as authority, and needs no citation.
        status, out, _ = self.check(*table_for(schema_bytes(base)), schema=schema_bytes(base), base=raw)
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority", out)
        self.assertIn("action:clear_flag", out)

    def test_change_class_authority_on_criteria_parameters_and_prose_ignored(self):
        held = {"code": "held", "message": "Held.", "none": [{"linked": {"from": "$unit", "link": "subject_holds"}}]}
        busy = {"code": "trunk_busy", "message": "Another merge holds this trunk.", "none": [{"present": "$trunk.active_merge"}]}
        owner = {"code": "archive_close_owner_word", "message": "Needs word.", "any": [{"exists": "$owner_word"}]}
        base = {
            "version": 1,
            "action_types": {
                "merge_unit": {"parameters": {"unit": {"type": "string"}}, "submission_criteria": [held, busy], "rules": []},
                "close_archive": {"parameters": {"owner_word": {"type": "string"}}, "submission_criteria": [owner], "rules": []},
            },
        }
        # Removing held criterion is authority.
        no_held = {"version": 2, "action_types": {**base["action_types"], "merge_unit": {**base["action_types"]["merge_unit"], "submission_criteria": [busy]}}}
        raw = schema_bytes(no_held)
        status, out, _ = self.check("- merge_unit: palantir/docs/foundry/action-types/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority (action:merge_unit)", out)
        # Removing owner_word criterion is authority.
        no_owner_crit = {"version": 2, "action_types": {**base["action_types"], "close_archive": {"parameters": {"owner_word": {"type": "string"}}, "submission_criteria": [], "rules": []}}}
        raw = schema_bytes(no_owner_crit)
        status, out, _ = self.check("- close_archive: palantir/docs/foundry/action-types/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority (action:close_archive)", out)
        # Removing owner_word parameter (even with criteria unchanged) is authority.
        no_owner_param = {"version": 2, "action_types": {**base["action_types"], "close_archive": {"parameters": {}, "submission_criteria": [owner], "rules": []}}}
        raw = schema_bytes(no_owner_param)
        status, out, _ = self.check("- close_archive: palantir/docs/foundry/action-types/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority (action:close_archive)", out)
        # Removing trunk_busy (whose message alone contains "holds") stays ordinary.
        no_busy = {"version": 2, "action_types": {**base["action_types"], "merge_unit": {**base["action_types"]["merge_unit"], "submission_criteria": [held]}}}
        raw = schema_bytes(no_busy)
        status, out, _ = self.check("- merge_unit: palantir/docs/foundry/action-types/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: ordinary\n", out)
        # Editing only the message text of held stays ordinary.
        edited_msg = {**held, "message": "Still held."}
        msg_only = {"version": 2, "action_types": {**base["action_types"], "merge_unit": {**base["action_types"]["merge_unit"], "submission_criteria": [edited_msg, busy]}}}
        raw = schema_bytes(msg_only)
        status, out, _ = self.check("- merge_unit: palantir/docs/foundry/action-types/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: ordinary\n", out)

    def test_change_class_authority_on_functions_objects_links_and_restricted(self):
        # Changing SQL of an authority gate function (by name or SQL body) is authority.
        for fname, old_sql in (("sql_auto_prune_gate_ok", "SELECT 'ok'"), ("sql_gate_check", "SELECT count(*) FROM object_hold")):
            with self.subTest(function=fname):
                base = {"version": 1, "functions": {fname: {"kind": "sql", "sql": old_sql}}}
                head = {"version": 2, "functions": {fname: {"kind": "sql", "sql": "SELECT 1"}}}
                raw = schema_bytes(head)
                status, out, _ = self.check(f"- {fname}: palantir/docs/foundry/functions/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 0, out)
                self.assertIn(f"ontology-pr: class: authority (function:{fname})", out)
        # Deleting authority object types and link types is authority.
        for name in ("hold", "owner_word", "install", "standing_prune_policy"):
            with self.subTest(object_type=name):
                base = {"version": 1, "object_types": {name: {"properties": {}}}}
                raw = schema_bytes({"version": 2, "object_types": {}})
                status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base))
                self.assertEqual(status, 0, out)
                self.assertIn(f"ontology-pr: class: authority (object:{name})", out)
        for name in ("hold_subject", "hold_lift_word", "install_owner_word", "criterion_waived_by", "intent_confirmed_by"):
            with self.subTest(link_type=name):
                base = {"version": 1, "link_types": {name: {"from": "a", "to": "b"}}}
                raw = schema_bytes({"version": 2, "link_types": {}})
                status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base))
                self.assertEqual(status, 0, out)
                self.assertIn(f"ontology-pr: class: authority (link:{name})", out)
        # Adding, removing, or changing restricted on a neutral object property is authority.
        plain = {"version": 1, "object_types": {"request": {"properties": {"words": {"type": "string"}}}}}
        marked = {"version": 2, "object_types": {"request": {"properties": {"words": {"type": "string", "restricted": True}}}}}
        unmarked = {"version": 2, "object_types": {"request": {"properties": {"words": {"type": "string", "restricted": False}}}}}
        for b, h in ((plain, marked), (marked, plain), (marked, unmarked)):
            with self.subTest(restricted=(b != plain)):
                raw = schema_bytes(h)
                status, out, _ = self.check("- request: palantir/docs/foundry/object-types/overview.md:1-5", "", *table_for(raw), schema=raw, base=schema_bytes(b), corpus="/nonexistent/corpus")
                self.assertEqual(status, 0, out)
                self.assertIn("ontology-pr: class: authority (object:request)", out)

    def test_change_class_authority_on_value_types_and_referenced_functions(self):
        base = {
            "version": 1,
            "value_types": {
                "act_class": {"base": "string", "enum": ["deletion", "hold_lift"]},
                "hold_status": {"base": "string", "enum": ["active", "lifted"]},
                "model_family": {"base": "string", "enum": ["anthropic", "google"]},
                "window_days": {"base": "integer"},
            },
            "object_types": {
                "owner_word": {"properties": {"act_class": {"type": {"value_type": "act_class"}}}},
                "hold": {"properties": {"status": {"type": {"value_type": "hold_status"}}}},
                "review": {"properties": {"family": {"type": {"value_type": "model_family"}}}},
            },
            "action_types": {
                "grant_standing_prune_policy": {"rules": [{"check": {"fn": "sql_policy_expiry_valid"}}]},
                "grant_owner_word": {"rules": [{"check": {"fn": "sql_outer"}}]},
                "plain_action": {"rules": [{"check": {"fn": "sql_plain"}}]},
            },
            "functions": {
                "sql_policy_expiry_valid": {"kind": "sql", "sql": "SELECT CASE WHEN :expires_at > :now THEN 1 ELSE 0 END"},
                "sql_outer": {"kind": "sql", "sql": "SELECT 1", "helper": {"fn": "sql_inner"}},
                "sql_inner": {"kind": "sql", "sql": "SELECT 1", "parameters": {"days": {"type": {"value_type": "window_days"}}}},
                "sql_plain": {"kind": "sql", "sql": "SELECT 1"},
            },
        }
        mutations = [
            ("act_class_add", {"value_types": {**base["value_types"], "act_class": {"base": "string", "enum": ["deletion", "hold_lift", "store_delete"]}}}, "value_type:act_class", True),
            ("act_class_drop", {"value_types": {**base["value_types"], "act_class": {"base": "string", "enum": ["hold_lift"]}}}, "value_type:act_class", True),
            ("hold_status_add", {"value_types": {**base["value_types"], "hold_status": {"base": "string", "enum": ["active", "lifted", "paused"]}}}, "value_type:hold_status", True),
            ("hold_status_delete", {"value_types": {k: v for k, v in base["value_types"].items() if k != "hold_status"}}, "value_type:hold_status", True),
            ("expiry_fn_sql", {"functions": {**base["functions"], "sql_policy_expiry_valid": {"kind": "sql", "sql": "SELECT 1"}}}, "function:sql_policy_expiry_valid", False),
            ("transitive_fn_sql", {"functions": {**base["functions"], "sql_inner": {**base["functions"]["sql_inner"], "sql": "SELECT 0"}}}, "function:sql_inner", False),
            ("transitive_vt", {"value_types": {**base["value_types"], "window_days": {"base": "string"}}}, "value_type:window_days", True),
        ]
        for label, patch, reason, needs_no_cite in mutations:
            with self.subTest(case=label):
                raw = schema_bytes({**base, "version": 2, **patch})
                lines = table_for(raw) if needs_no_cite else [f"- {reason.split(':', 1)[1]}: palantir/docs/foundry/functions/overview.md:1-5", "", *table_for(raw)]
                status, out, _ = self.check(*lines, schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 0, out)
                self.assertIn(f"ontology-pr: class: authority ({reason})", out)
        # Unrelated value_type and function edits stay ordinary.
        for label, patch, lines in (
            ("model_family", {"value_types": {**base["value_types"], "model_family": {"base": "string", "enum": ["anthropic", "google", "openai"]}}}, None),
            ("sql_plain", {"functions": {**base["functions"], "sql_plain": {"kind": "sql", "sql": "SELECT 2"}}}, "- sql_plain: palantir/docs/foundry/functions/overview.md:1-5"),
        ):
            with self.subTest(ordinary=label):
                raw = schema_bytes({**base, "version": 2, **patch})
                body = [lines, "", *table_for(raw)] if lines else table_for(raw)
                status, out, _ = self.check(*body, schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 0, out)
                self.assertIn("ontology-pr: class: ordinary\n", out)

    def test_citation_required_for_each_added_or_changed_construct(self):
        for section in ("object_types", "link_types", "action_types", "functions", "interfaces"):
            with self.subTest(section=section):
                base = {"version": 1, section: {}}
                head = {"version": 2, section: {"thing_one": {"description": "One."}, "thing_two": {"description": "Two."}}}
                raw = schema_bytes(head)
                only_one = "- thing_one: palantir/docs/foundry/ontology/overview.md:10-20"
                status, out, _ = self.check(only_one, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 1, out)
                self.assertIn(f"citation_missing: {section}.thing_two", out)
                self.assertNotIn(f"citation_missing: {section}.thing_one", out)
                self.assertIn("tools/find.py", out)

                both = [
                    "- `thing_one`: /root/workspace/external/reference-docs/palantir/docs/foundry/ontology/overview.md:10-20",
                    f"| {section} | `{section}.thing_two` | palantir/docs/foundry/ontology/overview.md:30 |",
                ]
                status, out, _ = self.check(*both, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 0, out)

        # Modifying an existing construct (beyond description) requires a citation.
        base = {"version": 1, "object_types": {"widget": {"description": "Old.", "properties": {"a": {"type": "string"}}}}}
        head = {"version": 2, "object_types": {"widget": {"description": "Old.", "properties": {"a": {"type": "integer"}}}}}
        raw = schema_bytes(head)
        status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 1, out)
        self.assertIn("citation_missing: object_types.widget", out)
        self.assertIn("tools/find.py", out)

    def test_removal_version_and_description_need_no_citation(self):
        base = {
            "version": 1,
            "object_types": {
                "kept": {"description": "Old.", "properties": {"p": {"type": "string", "description": "Old p."}}},
                "gone": {"description": "Removed."},
            },
            "action_types": {"gone_act": {"rules": []}},
        }
        head = {
            "version": 2,
            "object_types": {
                "kept": {"description": "New.", "properties": {"p": {"type": "string", "description": "New p."}}},
            },
            "action_types": {},
        }
        raw = schema_bytes(head)
        status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base))
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: ordinary\n", out)

    def test_citation_form_and_scope_checks(self):
        base = {"version": 1, "object_types": {}}
        head = {"version": 2, "object_types": {"widget": {}}}
        raw = schema_bytes(head)
        bad_forms = [
            ("palantir/docs/foundry/a.md", "citation_form"),
            ("palantir/docs/foundry/a.md:", "citation_form"),
            ("palantir/docs/foundry/a.md:abc", "citation_form"),
            ("palantir/docs/foundry/a.md:10-", "citation_form"),
            ("palantir/docs/foundry/a.md:1-2-3", "citation_form"),
            ("palantir/docs/foundry/../writing/a.md:1-5", "citation_form"),
            ("palantir/docs/foundry/a.md:0", "citation_range"),
            ("palantir/docs/foundry/a.md:0-5", "citation_range"),
            ("palantir/docs/foundry/a.md:20-10", "citation_range"),
            ("palantir/writing/a.md:1-5", "citation_missing"),
            ("anthropic/docs/a.md:1-5", "citation_missing"),
        ]
        for ref, code in bad_forms:
            with self.subTest(ref=ref):
                status, out, _ = self.check(f"- widget: {ref}", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 1, out)
                self.assertIn(f"ontology-pr: {code}: object_types.widget", out)
                self.assertIn("tools/find.py", out)

        # A code fence or a construct name inside the citation path does not satisfy the citation.
        fenced = ["```", "- widget: palantir/docs/foundry/a.md:1-5", "```"]
        status, out, _ = self.check(*fenced, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 1, out)
        self.assertIn("citation_missing: object_types.widget", out)

        path_only = "- note: palantir/docs/foundry/widget/overview.md:1-5"
        status, out, _ = self.check(path_only, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 1, out)
        self.assertIn("citation_missing: object_types.widget", out)

        # Prose mentioning widget without a citation does not block a later cited bullet.
        prose_and_cite = ["This PR adds widget.", "", "- widget: palantir/docs/foundry/a.md:1-5"]
        status, out, _ = self.check(*prose_and_cite, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)

    def test_citation_existence_when_corpus_is_present(self):
        with tempfile.TemporaryDirectory() as corpus:
            docs = Path(corpus) / "palantir" / "docs" / "foundry"
            docs.mkdir(parents=True)
            (docs / "ok.md").write_text("line1\nline2\nline3\n", encoding="utf-8")
            outside = Path(corpus) / "secret.md"
            outside.write_text("line1\nline2\n", encoding="utf-8")
            (docs / "escape.md").symlink_to(outside)

            base = {"version": 1, "object_types": {}}
            head = {"version": 2, "object_types": {"widget": {}}}
            raw = schema_bytes(head)

            ok_line = "- widget: palantir/docs/foundry/ok.md:1-3"
            status, out, _ = self.check(ok_line, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus=corpus)
            self.assertEqual(status, 0, out)

            for bad_line, code in (
                ("- widget: palantir/docs/foundry/ok.md:2-4", "citation_range"),
                ("- widget: palantir/docs/foundry/missing.md:1-2", "citation_missing_file"),
                ("- widget: palantir/docs/foundry/escape.md:1-2", "citation_missing_file"),
            ):
                with self.subTest(line=bad_line):
                    status, out, _ = self.check(bad_line, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus=corpus)
                    self.assertEqual(status, 1, out)
                    self.assertIn(f"ontology-pr: {code}: object_types.widget", out)
                    self.assertIn("tools/find.py", out)

    def test_base_sha_env_and_invalid_base_ref(self):
        with tempfile.TemporaryDirectory() as repo_dir:
            repo = Path(repo_dir)
            (repo / "ontology").mkdir()
            base = schema_bytes({"version": 1, "grants": [], "object_types": {}})
            head = schema_bytes({"version": 2, "grants": [{"role": "lead"}], "object_types": {"new_obj": {}}})
            (repo / "ontology" / "work.schema.json").write_bytes(base)
            git_env = {"PATH": os.environ["PATH"], "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}
            subprocess.run(["git", "-C", repo_dir, "init", "-q", "-b", "main"], check=True, env=git_env)
            subprocess.run(["git", "-C", repo_dir, "add", "."], check=True, env=git_env)
            subprocess.run(["git", "-C", repo_dir, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "base"], check=True, env=git_env)
            base_sha = subprocess.check_output(["git", "-C", repo_dir, "rev-parse", "HEAD"], text=True, env=git_env).strip()
            (repo / "ontology" / "work.schema.json").write_bytes(head)

            body = "\n".join(["- new_obj: palantir/docs/foundry/a.md:1-2", "", *table_for(head)])
            env = dict(git_env, PR_BODY=body, BASE_SHA=base_sha)
            done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--corpus", "/nonexistent/corpus"],
                                  cwd=repo_dir, env=env, capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            self.assertIn("ontology-pr: class: authority", done.stdout)

            # Invalid base ref starting with '-' fails as usage error (exit 2).
            bad = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--base-ref", "-bad"],
                                 cwd=repo_dir, env=env, capture_output=True, text=True)
            self.assertEqual(bad.returncode, 2)


if __name__ == "__main__":
    unittest.main()
