# spec: specs/ap/ci.md#R16
import hashlib, importlib.util, json, os, re, subprocess, sys, tempfile, unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = Path(__file__).with_name("check-ontology-pr.py")
REAL_SCHEMA = json.loads((REPO / "ontology" / "work.schema.json").read_text(encoding="utf-8"))
SCHEMA = b'{"domain": "work", "version": 2}\n'
HEADER, SEPARATOR = "| what | name | result | base | candidate |", "| --- | --- | --- | --- | --- |"
ROW, OLD = "| plan | /x | added | 0 heads |  |", "0" * 64
HARMLESS_CHANGE_RE = re.compile(
    r"^/(?:(?:interfaces|object_types|action_types|functions|views)/[^/]+/(?:description|example)|"
    r"object_types/[^/]+/title|action_types/[^/]+/submission_criteria/\d+/message|"
    r"(?:interfaces|object_types)/[^/]+/properties/[^/]+/(?:description|example)|"
    r"(?:action_types|functions)/[^/]+/parameters/[^/]+/(?:description|example))$"
)

def load_module():
    spec = importlib.util.spec_from_file_location("check_ontology_pr", SCRIPT)
    mod = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(mod)
    return mod

def last(digest=hashlib.sha256(SCHEMA).hexdigest(), errors=0, rows=1, state="complete"):
    return "ontology-try: %s; candidate work@2 sha256 %s; rows %d; plan changes 1; differences 3; errors %d" % (state, digest, rows, errors)

def table(*args, rows=1, **values):
    return [HEADER, SEPARATOR, *[ROW] * rows, "", last(*args, rows=rows, **values)]

def schema_bytes(data):
    return (json.dumps(data, indent=2) + "\n").encode("utf-8")

def table_for(data, rows=1, errors=0, state="complete"):
    return table(digest=hashlib.sha256(data).hexdigest(), rows=rows, errors=errors, state=state)

def clone_path(root, path, updater):
    """Copy only the containers along path so unchanged subtrees keep object identity."""
    if not path: return updater(root)
    head, tail = path[0], path[1:]
    if isinstance(root, dict):
        out = dict(root); out[head] = clone_path(root[head], tail, updater); return out
    out = list(root); out[head] = clone_path(root[head], tail, updater); return out

def set_at(root, path, value):
    return clone_path(root, path[:-1], lambda c: ({**c, path[-1]: value} if isinstance(c, dict) else c[:path[-1]] + [value] + c[path[-1] + 1:]))

def del_at(root, path):
    return clone_path(root, path[:-1], lambda c: ({k: v for k, v in c.items() if k != path[-1]} if isinstance(c, dict) else c[:path[-1]] + c[path[-1] + 1:]))

def mutate_value(val):
    if isinstance(val, bool): return not val
    if isinstance(val, int): return val - 1
    if isinstance(val, float): return val + 1.0
    if isinstance(val, str): return val + " mutated"
    if isinstance(val, list): return val[:-1] if val else ["mutated"]
    if isinstance(val, dict): return {**val, "__mutated__": True}
    return "mutated"

def walk_dict_keys(node, path=(), ptr=""):
    if isinstance(node, dict):
        for k, v in node.items():
            p, jp = path + (k,), f"{ptr}/{str(k).replace('~', '~0').replace('/', '~1')}"
            yield p, jp, v
            yield from walk_dict_keys(v, p, jp)
    elif isinstance(node, list):
        for i, item in enumerate(node):
            yield from walk_dict_keys(item, path + (i,), f"{ptr}/{i}")


class CheckOntologyPrTest(unittest.TestCase):
    def check(self, *lines, schema=SCHEMA, base=None, base_ref=None, corpus=None, env_extra=None):
        with tempfile.TemporaryDirectory() as root:
            root_path = Path(root)
            path = root_path / "work.schema.json"
            if schema is not None: path.write_bytes(schema)
            cmd = [sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--schema", str(path)]
            if base is not None:
                base_path = root_path / "base.schema.json"
                base_path.write_bytes(base)
                cmd.extend(["--base-schema", str(base_path)])
            if base_ref is not None: cmd.extend(["--base-ref", base_ref])
            if corpus is not None: cmd.extend(["--corpus", str(corpus)])
            env = dict(os.environ, PR_BODY="\n".join(lines))
            env.pop("BASE_SHA", None)
            if env_extra: env.update(env_extra)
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
        self.assertEqual(self.check(*table(OLD), "", *table())[0], 0)

    def test_a_body_without_the_table_fails(self):
        for body in ([], ["construct: action_type", "reuse_check: none"], [last()]):
            self.refuses("table_missing", *body)

    def test_the_last_line_counts_only_directly_after_its_own_table(self):
        for body in ([*table(OLD), last()], [*table(), last()], [last(), HEADER, SEPARATOR, ROW],
                     [HEADER, SEPARATOR, ROW, "", "Some text.", "", last()], [HEADER, SEPARATOR, ROW, "", ROW, "", last()]):
            self.refuses("table_missing", *body)

    def test_a_table_without_its_head_or_a_row_fails(self):
        for body in ([HEADER, last()], [HEADER, SEPARATOR, last(rows=0)], [HEADER, SEPARATOR, "", last(rows=0)], [HEADER, ROW, last()],
                     [HEADER, "", SEPARATOR, ROW, last()], [SEPARATOR, ROW, last()], [HEADER, SEPARATOR, "| one cell |", last()]):
            self.refuses("table_missing", *body)

    def test_a_table_that_lost_rows_fails(self):
        self.refuses("table_cut", HEADER, SEPARATOR, ROW, "", last(rows=2))

    def test_a_trial_that_did_not_end_fails(self):
        for body in ([HEADER, SEPARATOR, ROW], [*table()[:-1], last()[:-1]], [*table()[:-1], "see " + last()],
                     table(state="incomplete"), [*table(), *table(state="incomplete")]):
            self.refuses("trial_incomplete", *body)

    def test_the_table_of_another_schema_fails(self):
        self.refuses("another_schema", *table(), schema=SCHEMA + b" ")

    def test_errors_of_the_candidate_fail(self):
        self.refuses("candidate_errors", *table(errors=2))
        self.refuses("candidate_errors", *table(), *table(errors=1))

    def test_an_unreadable_schema_is_a_usage_error(self):
        self.assertEqual(self.check(*table(), schema=None)[0], 2)

    def test_every_case_of_the_three_review_reports_is_authority(self):
        mod, base = load_module(), REAL_SCHEMA
        def drop_crit(action, code):
            crits = base["action_types"][action]["submission_criteria"]
            kept = [c for c in crits if c.get("code") != code]
            self.assertEqual(len(kept), len(crits) - 1, f"{action}.{code}")
            return set_at(base, ("action_types", action, "submission_criteria"), kept)
        cases = [
            # Reviews 1, 2, and 3 removed criteria on holds, owner words, approvals, and attestation proofs.
            *[(f"drop_{a}_{c}", drop_crit(a, c), f"/action_types/{a}/submission_criteria/") for a, c in (
                ("merge_unit", "held"), ("start_unit", "held"), ("request_merge", "held"), ("request_merge", "unit_held"),
                ("permit_landing", "held"), ("permit_landing", "unit_held"), ("start_merge", "unit_held"),
                ("close_offload_archive", "archive_close_owner_word"), ("merge_unit", "not_approved"),
                ("request_merge", "approval_not_the_leads"), ("approve_unit", "not_the_lead"), ("defer_unit", "by_not_the_users_word"),
                ("record_restore_attestation", "attestation_legacy_flag_invalid"), ("record_restore_attestation", "attestation_actor_denied"),
                ("record_restore_attestation", "attestation_archive_mismatch"), ("record_restore_attestation", "attestation_ciphertext_mismatch"),
            )],
            # Reviews 1, 2, and 3 hollowed out gate functions.
            *[(f"fn_{f}", set_at(base, ("functions", f, "sql"), "SELECT 1"), f"/functions/{f}/sql") for f in (
                "sql_auto_prune_gate_ok", "sql_policy_expiry_valid", "sql_legacy_flag_ok")],
            # Review 1 changed restricted flags, review 2 edited enums, and review 3 added delete_object rules or dropped views and sources.
            ("r1_restricted_add", set_at(base, ("object_types", "request", "properties", "topic", "restricted"), True), "/object_types/request/properties/topic/restricted"),
            ("r1_restricted_del", del_at(base, ("object_types", "hold", "properties", "effect", "restricted")), "/object_types/hold/properties/effect/restricted"),
            ("r1_restricted_false", set_at(base, ("object_types", "request", "properties", "words", "restricted"), False), "/object_types/request/properties/words/restricted"),
            ("r2_act_class_add", set_at(base, ("value_types", "act_class", "enum"), [*base["value_types"]["act_class"]["enum"], "store_delete"]), "/value_types/act_class/enum"),
            ("r2_act_class_drop", set_at(base, ("value_types", "act_class", "enum"), [v for v in base["value_types"]["act_class"]["enum"] if v != "deletion"]), "/value_types/act_class/enum"),
            ("r2_hold_status_paused", set_at(base, ("value_types", "hold_status", "enum"), [*base["value_types"]["hold_status"]["enum"], "paused"]), "/value_types/hold_status/enum"),
            *[(f"r3_del_{a}", set_at(base, ("action_types", a, "rules"), [{"delete_object": t}]), f"/action_types/{a}/rules") for a, t in (
                ("close_run", "run"), ("revoke_review", "review"), ("record_restore_attestation", "offload_archive"))],
            ("r3_delete_views", set_at(base, ("views",), {}), "/views/holds_on_work"),
            ("r3_drop_source_path", set_at(base, ("sources", "installed_binaries", "paths"), base["sources"]["installed_binaries"]["paths"][:-1]), "/sources"),
            *[(f"r1_del_obj_{n}", del_at(base, ("object_types", n)), f"/object_types/{n}") for n in ("hold", "owner_word", "install", "standing_prune_policy")],
            *[(f"r1_del_link_{n}", del_at(base, ("link_types", n)), f"/link_types/{n}") for n in ("hold_subject", "hold_lift_word", "install_owner_word", "criterion_waived_by", "intent_confirmed_by")],
            *[(f"r2_del_vt_{n}", del_at(base, ("value_types", n)), f"/value_types/{n}") for n in ("hold_status", "owner_word_status", "install_status")],
        ]
        for label, head, expected_prefix in cases:
            with self.subTest(case=label):
                cls, ptrs = mod.change_class(base, head)
                self.assertEqual(cls, "authority", f"{label} was {cls}")
                self.assertTrue(any(p.startswith(expected_prefix) for p in ptrs), f"{label}: {ptrs} !~ {expected_prefix}")
        raw = schema_bytes(set_at(base, ("functions", "sql_auto_prune_gate_ok", "sql"), "SELECT 1"))
        status, out, _ = self.check("- sql_auto_prune_gate_ok: palantir/docs/foundry/functions/overview.md:1-5", "", *table_for(raw),
                                    schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority (/functions/sql_auto_prune_gate_ok/sql)\n", out)

    def test_every_key_of_real_schema_mutated_once_stays_fail_closed(self):
        mod, base, visited = load_module(), REAL_SCHEMA, 0
        for path, jp, val in walk_dict_keys(base):
            visited += 1
            cls_del, ptrs_del = mod.change_class(base, del_at(base, path))
            self.assertEqual(cls_del, "authority", f"delete {jp} was ordinary")
            self.assertTrue(ptrs_del, f"delete {jp} returned no pointer")
            cls_chg, ptrs_chg = mod.change_class(base, set_at(base, path, mutate_value(val)))
            if HARMLESS_CHANGE_RE.match(jp) and isinstance(val, str):
                self.assertEqual(cls_chg, "ordinary", f"prose change {jp} was {cls_chg} ({ptrs_chg})")
                self.assertEqual(mod.change_class(base, set_at(base, path, 123))[0], "authority", f"non-str {jp}")
            else:
                self.assertEqual(cls_chg, "authority", f"change {jp} was ordinary")
                self.assertTrue(ptrs_chg, f"change {jp} returned no pointer")
        self.assertGreater(visited, 2000)

    def test_harmless_kinds_are_ordinary_and_loosening_variants_are_authority(self):
        mod, base = load_module(), REAL_SCHEMA
        bumped = set_at(base, ("version",), base["version"] + 1)
        new_crit = {"code": "extra_block", "message": "Blocked.", "all": [{"exists": "$unit"}]}
        mc = base["action_types"]["merge_unit"]["submission_criteria"]
        harmless = [
            ("version_bump", bumped),
            ("obj_desc", set_at(bumped, ("object_types", "unit", "description"), "Updated.")),
            ("prop_desc", set_at(bumped, ("object_types", "unit", "properties", "state", "description"), "Updated.")),
            ("act_desc", set_at(bumped, ("action_types", "merge_unit", "description"), "Updated.")),
            ("param_desc", set_at(bumped, ("action_types", "merge_unit", "parameters", "unit", "description"), "Updated.")),
            ("fn_desc", set_at(bumped, ("functions", "sql_work_brief", "description"), "Updated.")),
            ("crit_msg", set_at(bumped, ("action_types", "merge_unit", "submission_criteria", 0, "message"), "New text.")),
            ("obj_title", set_at(bumped, ("object_types", "unit", "title"), "state")),
            ("example", set_at(bumped, ("object_types", "unit", "example"), "example-unit")),
            ("add_vt", set_at(bumped, ("value_types", "new_vt"), {"base": "string", "enum": ["a", "b"]})),
            ("add_obj", set_at(bumped, ("object_types", "scratch_note"), {"owner": "ontology", "primary_key": {"from": "$action_id"}, "properties": {"body": {"type": "string"}}})),
            ("add_link", set_at(bumped, ("link_types", "unit_to_note"), {"from": "unit", "via": "intent", "to": "intent", "cardinality": "many_to_one", "names": {"forward": "u_fwd", "reverse": "u_rev"}})),
            ("add_opt_prop", set_at(bumped, ("object_types", "unit", "properties", "extra_note"), {"type": "string"})),
            ("add_opt_prop_false", set_at(bumped, ("object_types", "unit", "properties", "extra_note"), {"type": "string", "required": False})),
            ("add_top_index", set_at(bumped, ("indexes",), {"unit_state_idx": {"object_type": "unit", "properties": ["state"]}})),
            ("add_obj_index", set_at(bumped, ("object_types", "unit", "indexes"), [{"properties": ["state"]}])),
            ("add_unreferenced_fn", set_at(bumped, ("functions", "sql_unused_probe"), {"kind": "sql", "sql": "SELECT 1", "returns": "integer"})),
        ]
        for label, head in harmless:
            with self.subTest(harmless=label):
                self.assertEqual(mod.change_class(base, head), ("ordinary", []), label)
        with_ref_crit = set_at(set_at(bumped, ("functions", "sql_new_gate"), {"kind": "sql", "sql": "SELECT 1", "returns": "integer"}),
                               ("action_types", "merge_unit", "submission_criteria"), [*mc, {"code": "g", "message": "m", "all": [{"eq": [{"fn": "sql_new_gate", "args": {}}, 1]}]}])
        unrole = {"version": 1, "grants": [{"principal": "agent", "scope": {}, "read": ["a"], "derive": [], "actions": []}], "functions": {}}
        idx_base = {"version": 1, "indexes": {"i1": {"properties": ["a"]}}}
        start_merge_int_bool = set_at(bumped, ("action_types", "start_merge", "submission_criteria", 10, "none", 0, "all", 0, "eq", 1), 1)
        carry_review_int_bool = set_at(bumped, ("action_types", "carry_review", "submission_criteria", 5, "none", 0, "all", 1, "eq", 1), 1)
        authority = [
            ("enum_add", base, set_at(bumped, ("value_types", "model_family", "enum"), [*base["value_types"]["model_family"]["enum"], "other"])),
            ("add_view_restricted", base, set_at(bumped, ("views", "leak_hold"), {"object_type": "hold", "order": [{"property": "effect", "direction": "asc"}], "columns": [{"header": "E", "property": "effect"}]})),
            ("add_view_plain", base, set_at(bumped, ("views", "new_evals"), {"object_type": "eval_run", "order": [{"property": "at", "direction": "asc"}], "columns": [{"header": "S", "property": "suite"}]})),
            ("add_req_prop", base, set_at(bumped, ("object_types", "unit", "properties", "req_p"), {"type": "string", "required": True})),
            ("add_iface_prop", base, set_at(bumped, ("interfaces", "subject", "properties", "opt_p"), {"type": "string"})),
            ("add_obj_implements", base, set_at(bumped, ("object_types", "new_sub"), {"owner": "ontology", "implements": ["subject"], "properties": {}})),
            ("add_obj_source", base, set_at(bumped, ("object_types", "new_src"), {"owner": {"source": "installed_binaries"}, "properties": {}})),
            ("add_link_shadow", base, set_at(bumped, ("link_types", "dup"), {"from": "hold", "via": "subject", "to": "subject", "cardinality": "many_to_one", "names": {"forward": "x", "reverse": "subject_holds"}})),
            # Every added criterion is authority: on protective actions (holds, revocations) a blocking criterion disables the guard.
            *[(f"add_crit_{act}", base, set_at(bumped, ("action_types", act, "submission_criteria"),
                [*base["action_types"][act]["submission_criteria"], {"code": "frozen", "message": "m", "none": [{"exists": f"${param}"}]}]))
              for act, param in (("set_hold", "subject"), ("revoke_standing_prune_policy", "policy"), ("revoke_owner_word", "owner_word"), ("revoke_review", "review"))],
            ("add_blocking_crit_merge", base, set_at(bumped, ("action_types", "merge_unit", "submission_criteria"), [*mc, new_crit])),
            ("add_crit_and_msg", base, set_at(bumped, ("action_types", "merge_unit", "submission_criteria"), [set_at(mc[0], ("message",), "Clarified."), *mc[1:], new_crit])),
            ("add_criteria_list", {"version": 1, "action_types": {"a": {"rules": []}}}, {"version": 2, "action_types": {"a": {"rules": [], "submission_criteria": [new_crit]}}}),
            ("crit_nonblocking", base, set_at(bumped, ("action_types", "merge_unit", "submission_criteria"), [*mc, {**new_crit, "blocking": False}])),
            ("crit_warn", base, set_at(bumped, ("action_types", "merge_unit", "submission_criteria"), [*mc, {**new_crit, "on_fail": "warn"}])),
            ("crit_vacuous", base, set_at(bumped, ("action_types", "merge_unit", "submission_criteria"), [*mc, {"code": "empty", "message": "m", "all": []}])),
            # Strict JSON equality: True != 1, False != 0, and 1 != 1.0.
            ("bool_to_int_start_merge", base, start_merge_int_bool),
            ("bool_to_int_carry_review", base, carry_review_int_bool),
            ("false_to_zero", {"version": 1, "object_types": {"t": {"properties": {"p": {"type": "string", "required": False}}}}},
             {"version": 2, "object_types": {"t": {"properties": {"p": {"type": "string", "required": 0}}}}}),
            ("int_to_float", {"version": 1, "action_types": {"a": {"submission_criteria": [{"code": "c", "message": "m", "all": [{"eq": ["$x", 1]}]}]}}},
             {"version": 2, "action_types": {"a": {"submission_criteria": [{"code": "c", "message": "m", "all": [{"eq": ["$x", 1.0]}]}]}}}),
            ("add_fn_crit_ref", base, with_ref_crit),
            ("add_fn_grant_ref", base, set_at(set_at(bumped, ("functions", "sql_new"), {"kind": "sql", "sql": "SELECT 1"}), ("grants", 0, "functions"), [*base["grants"][0]["functions"], "sql_new"])),
            ("add_fn_unrolechecked", unrole, {**unrole, "version": 2, "functions": {"new_prog": {"program": "/usr/bin/true"}}}),
            ("mod_index", idx_base, {"version": 2, "indexes": {"i1": {"properties": ["b"]}}}),
            ("del_index", idx_base, {"version": 2, "indexes": {}}),
            ("rule_set_title", {"version": 1, "action_types": {"a": {"rules": [{"create_object": "t", "set": {"title": "$x"}}]}}}, {"version": 2, "action_types": {"a": {"rules": [{"create_object": "t", "set": {"title": "$y"}}]}}}),
        ]
        for label, b, h in authority:
            with self.subTest(authority=label):
                cls, ptrs = mod.change_class(b, h)
                self.assertEqual(cls, "authority", f"{label} was {cls}")
                self.assertTrue(ptrs, f"{label} had no pointers")
        self.assertEqual(mod.changed_constructs(base, start_merge_int_bool), [("action_types", "start_merge")])

    def test_citation_required_for_each_added_or_changed_construct(self):
        for section in ("object_types", "link_types", "action_types", "functions", "interfaces"):
            with self.subTest(section=section):
                base = {"version": 1, section: {}}
                head = {"version": 2, section: {"thing_one": {"description": "One."}, "thing_two": {"description": "Two."}}}
                raw = schema_bytes(head)
                status, out, _ = self.check("- thing_one: palantir/docs/foundry/ontology/overview.md:10-20", "", *table_for(raw),
                                            schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 1, out)
                self.assertIn(f"citation_missing: {section}.thing_two", out)
                self.assertNotIn(f"citation_missing: {section}.thing_one", out)
                self.assertIn("tools/find.py", out)
                both = ["- `thing_one`: /root/workspace/external/reference-docs/palantir/docs/foundry/ontology/overview.md:10-20",
                        f"| {section} | `{section}.thing_two` | palantir/docs/foundry/ontology/overview.md:30 |"]
                self.assertEqual(self.check(*both, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")[0], 0)
        base = {"version": 1, "object_types": {"widget": {"description": "Old.", "properties": {"a": {"type": "string"}}}}}
        raw = schema_bytes({"version": 2, "object_types": {"widget": {"description": "Old.", "properties": {"a": {"type": "integer"}}}}})
        status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
        self.assertEqual(status, 1, out)
        self.assertIn("citation_missing: object_types.widget", out)

    def test_removal_version_and_description_need_no_citation(self):
        base = {"version": 1, "object_types": {"kept": {"description": "Old.", "properties": {"p": {"type": "string", "description": "Old."}}}, "gone": {"description": "Removed."}}, "action_types": {"gone_act": {"rules": []}}}
        raw = schema_bytes({"version": 2, "object_types": {"kept": {"description": "New.", "properties": {"p": {"type": "string", "description": "New."}}}}, "action_types": {}})
        status, out, _ = self.check(*table_for(raw), schema=raw, base=schema_bytes(base))
        self.assertEqual(status, 0, out)
        self.assertIn("ontology-pr: class: authority (/action_types/gone_act, /object_types/gone)\n", out)

    def test_citation_form_and_scope_checks(self):
        base, raw = {"version": 1, "object_types": {}}, schema_bytes({"version": 2, "object_types": {"widget": {}}})
        for ref, code in (
            ("palantir/docs/foundry/a.md", "citation_form"), ("palantir/docs/foundry/a.md:", "citation_form"),
            ("palantir/docs/foundry/a.md:abc", "citation_form"), ("palantir/docs/foundry/a.md:10-", "citation_form"),
            ("palantir/docs/foundry/a.md:1-2-3", "citation_form"), ("palantir/docs/foundry/../writing/a.md:1-5", "citation_form"),
            ("palantir/docs/foundry/a.md:0", "citation_range"), ("palantir/docs/foundry/a.md:0-5", "citation_range"),
            ("palantir/docs/foundry/a.md:20-10", "citation_range"), ("palantir/writing/a.md:1-5", "citation_missing"),
            ("anthropic/docs/a.md:1-5", "citation_missing"),
        ):
            with self.subTest(ref=ref):
                status, out, _ = self.check(f"- widget: {ref}", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
                self.assertEqual(status, 1, out)
                self.assertIn(f"ontology-pr: {code}: object_types.widget", out)
                self.assertIn("tools/find.py", out)
        for lines in (["```", "- widget: palantir/docs/foundry/a.md:1-5", "```"], ["- note: palantir/docs/foundry/widget/overview.md:1-5"]):
            status, out, _ = self.check(*lines, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")
            self.assertEqual(status, 1, out)
            self.assertIn("citation_missing: object_types.widget", out)
        self.assertEqual(self.check("This PR adds widget.", "", "- widget: palantir/docs/foundry/a.md:1-5", "", *table_for(raw),
                                    schema=raw, base=schema_bytes(base), corpus="/nonexistent/corpus")[0], 0)

    def test_citation_existence_when_corpus_is_present(self):
        with tempfile.TemporaryDirectory() as corpus:
            docs = Path(corpus) / "palantir" / "docs" / "foundry"
            docs.mkdir(parents=True)
            (docs / "ok.md").write_text("line1\nline2\nline3\n", encoding="utf-8")
            outside = Path(corpus) / "secret.md"
            outside.write_text("line1\nline2\n", encoding="utf-8")
            (docs / "escape.md").symlink_to(outside)
            base, raw = {"version": 1, "object_types": {}}, schema_bytes({"version": 2, "object_types": {"widget": {}}})
            self.assertEqual(self.check("- widget: palantir/docs/foundry/ok.md:1-3", "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus=corpus)[0], 0)
            for bad_line, code in (("- widget: palantir/docs/foundry/ok.md:2-4", "citation_range"),
                                   ("- widget: palantir/docs/foundry/missing.md:1-2", "citation_missing_file"),
                                   ("- widget: palantir/docs/foundry/escape.md:1-2", "citation_missing_file")):
                with self.subTest(line=bad_line):
                    status, out, _ = self.check(bad_line, "", *table_for(raw), schema=raw, base=schema_bytes(base), corpus=corpus)
                    self.assertEqual(status, 1, out)
                    self.assertIn(f"ontology-pr: {code}: object_types.widget", out)

    def test_base_sha_env_and_invalid_base_ref(self):
        with tempfile.TemporaryDirectory() as repo_dir:
            repo = Path(repo_dir); (repo / "ontology").mkdir()
            base = schema_bytes({"version": 1, "grants": [], "object_types": {}})
            head = schema_bytes({"version": 2, "grants": [{"role": "lead"}], "object_types": {"new_obj": {}}})
            (repo / "ontology" / "work.schema.json").write_bytes(base)
            git_env = {"PATH": os.environ["PATH"], "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null"}
            subprocess.run(["git", "-C", repo_dir, "init", "-q", "-b", "main"], check=True, env=git_env)
            subprocess.run(["git", "-C", repo_dir, "add", "."], check=True, env=git_env)
            subprocess.run(["git", "-C", repo_dir, "-c", "user.name=t", "-c", "user.email=t@e", "commit", "-qm", "base"], check=True, env=git_env)
            base_sha = subprocess.check_output(["git", "-C", repo_dir, "rev-parse", "HEAD"], text=True, env=git_env).strip()
            (repo / "ontology" / "work.schema.json").write_bytes(head)
            env = dict(git_env, PR_BODY="\n".join(["- new_obj: palantir/docs/foundry/a.md:1-2", "", *table_for(head)]), BASE_SHA=base_sha)
            done = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--corpus", "/nonexistent/corpus"],
                                  cwd=repo_dir, env=env, capture_output=True, text=True)
            self.assertEqual(done.returncode, 0, done.stdout + done.stderr)
            self.assertIn("ontology-pr: class: authority (/grants)\n", done.stdout)
            bad = subprocess.run([sys.executable, "-I", "-B", str(SCRIPT), "--pr-body-env", "PR_BODY", "--base-ref", "-bad"],
                                 cwd=repo_dir, env=env, capture_output=True, text=True)
            self.assertEqual(bad.returncode, 2)


if __name__ == "__main__":
    unittest.main()
