"""Tests of evals/batch/decisions/build, read and compare, the decision job of the batch evaluations, run as programs
against a fake `ont` that serves invented records and log rows (no model, no network, no engine, no store of the
host). Contract: evals/batch/decisions/README.md."""
import hashlib
import importlib.machinery
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
JOB = REPO / "evals" / "batch" / "decisions"
PY = sys.executable
HOME = os.environ.get("HOME", "/")
SINCE, UNTIL = "2026-11-14", "2026-12-14"
SESSION_MARKER = "OEC-MARKER-SESSION"
ACADEMY_MARKER = "OEC-MARKER-ACADEMY"
RESTRICTED_MARKER = "OEC-MARKER-RESTRICTED"


def load(name, path):
    loader = importlib.machinery.SourceFileLoader(name, str(path))
    mod = importlib.util.module_from_spec(importlib.util.spec_from_loader(name, loader))
    loader.exec_module(mod)
    return mod


LIB = load("batch_lib", REPO / "evals" / "batch" / "lib.py")
SCHEMA = json.loads((REPO / "ontology" / "work.schema.json").read_text())
# The properties ontology/work.schema.json marks restricted: the fake engine leaves them out of a search with
# "export": true, as the engine does (engine specs/ont/read-sql.md R44), and refuses a log with export.
RESTRICTED = {t: sorted(p for p, d in o["properties"].items() if d.get("restricted") is True)
              for t, o in json.loads((REPO / "ontology" / "work.schema.json").read_text())["object_types"].items()}
RESTRICTED = {t: ps for t, ps in RESTRICTED.items() if ps}
AREAS = [a["area"] for a in json.loads((JOB / "areas.json").read_text())]

# The fake engine: objects by type and log rows in ont-state.json beside its directory; every call recorded with
# the names of its environment.
FAKE_ONT = r'''#!@PY@ -I
import json, os, sys
STATE = os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "ont-state.json")
with open(STATE) as f:
    st = json.load(f)
args = sys.argv[1:]
raw = sys.stdin.read()
body = json.loads(raw) if raw else None
st["log"].append({"argv": list(args), "body": body, "env": sorted(k for k in os.environ if k.startswith("ONT_"))})
def out(v, code=0):
    with open(STATE + ".tmp", "w") as f:
        json.dump(st, f)
    os.replace(STATE + ".tmp", STATE)
    print(json.dumps(v))
    sys.exit(code)
if args[:1] == ["--store"]:
    args = args[2:]
def fields_of(f):
    return {p: {"kind": "value", "value": v} for p, v in f.items()}
RESTRICTED = @RESTRICTED@
def exported(kind, f):
    return {p: v for p, v in f.items() if body.get("export") is not True or p not in RESTRICTED.get(kind, [])}
if args == ["search"]:
    kind = body["object_type"]
    if st.get("search_fails") == kind:
        out({"status": "refused", "code": "store_unavailable"}, 3)
    rows = sorted(st["objects"].get(kind, {}).items())
    for c in body["where"]["all"]:
        if "eq" in c:
            rows = [(k, f) for k, f in rows if f.get(c["eq"][0]) == c["eq"][1]]
        elif "in" in c:
            rows = [(k, f) for k, f in rows if f.get(c["in"][0]) in c["in"][1]]
        else:
            out({"status": "refused", "code": "bad_filter"}, 2)
    start = int(body.get("continuation") or 0)
    page = min(int(body.get("limit", 15)), 4)
    chunk = rows[start:start + page]
    nxt = str(start + page) if start + page < len(rows) else None
    objs = [{"id": {"object_type": kind, "native_key": k}, "head": {"fields": fields_of(exported(kind, f))}}
            for k, f in chunk]
    out({"status": "ok", "result": {"objects": objs, "basis": {"qualified": True}, "continuation": nxt}})
if args == ["log"]:
    if "export" in body:
        out({"status": "refused", "code": "export_forbidden_on_log"}, 2)
    if st.get("log_no_withheld"):
        out({"status": "ok", "result": {"rows": [], "continuation": None}})
    rows = [r for r in st["rows"] if body["since"] <= r["submitted_at"] < body["until"]
            and r["action_type"] == body.get("action_type", r["action_type"])]
    rows.sort(key=lambda r: r["submitted_at"], reverse=True)
    if not body.get("parameters"):
        rows = [{k: v for k, v in r.items() if k != "parameters"} for r in rows]
    start = int(body.get("continuation") or 0)
    chunk = rows[start:start + 3]
    nxt = str(start + 3) if start + 3 < len(rows) else None
    out({"status": "ok", "result": {"rows": chunk, "withheld": 0, "continuation": nxt}})
out({"status": "refused", "code": "usage"}, 2)
'''


def sha(text):
    return hashlib.sha256(text.encode("utf-8")).hexdigest()


def oid(kind, key):
    return {"object_type": kind, "namespace": LIB.NAMESPACE, "native_key": key}


def succeeded(key, body=None, stop="end_turn", text=None):
    text = json.dumps(body) if text is None else text
    message = {"id": "msg_1", "type": "message", "role": "assistant", "model": "m", "stop_reason": stop,
               "content": [{"type": "text", "text": text}], "usage": {"input_tokens": 1, "output_tokens": 1}}
    return json.dumps({"custom_id": key, "result": {"type": "succeeded", "message": message}})


def entry(key, decision_type, area="next_held_owed", data=("unit.state",), logic="the rule", action="none",
          security="lead", fixed_rule=True):
    return {"key": key, "decision_type": decision_type, "area": area, "data": list(data), "logic": logic,
            "action": action, "security": security, "fixed_rule": fixed_rule}


class Case(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(os.path.realpath(tmp.name))
        self.bin = self.tmp / "bin"
        self.bin.mkdir()
        (self.bin / "ont").write_text(FAKE_ONT.replace("@PY@", PY).replace("@RESTRICTED@", json.dumps(RESTRICTED)))
        (self.bin / "ont").chmod(0o755)
        self.put({"objects": {}, "rows": [], "log": []})
        self.n = 0

    def path(self, name):
        self.n += 1
        return self.tmp / f"{self.n}-{name}"

    def state(self):
        return json.loads((self.tmp / "ont-state.json").read_text())

    def put(self, st):
        (self.tmp / "ont-state.json").write_text(json.dumps(st))

    def set(self, **flags):
        st = self.state()
        st.update(flags)
        self.put(st)

    def add(self, otype, key, **fields):
        st = self.state()
        st["objects"].setdefault(otype, {})[key] = {k: v for k, v in fields.items() if v is not None}
        self.put(st)

    def row(self, action_id, action_type, at, parameters=None, edits=(), domain="work"):
        st = self.state()
        st["rows"].append({"action_id": action_id, "action_type": action_type, "submitted_at": at, "domain": domain,
                           "outcome": "applied", "actor": {"principal": "agent"}, "parameters": parameters or {},
                           "edits": [{"change": "modify", "id": e} for e in edits]})
        self.put(st)

    def calls(self):
        return self.state()["log"]

    def prog(self, name, args, code=0, env=None):
        environ = {"PATH": os.environ["PATH"], "HOME": HOME, "ONT_BIN": str(self.bin / "ont"),
                   "ONT_ROLE": "lead", "ONT_AGENT": "someone", **(env or {})}
        p = subprocess.run([PY, "-I", "-B", str(JOB / name), *map(str, args)], capture_output=True, text=True,
                           env=environ)
        self.assertEqual(p.stderr, "")
        lines = p.stdout.splitlines()
        self.assertEqual(len(lines), 1, p.stdout)
        self.assertEqual(p.returncode, code, p.stdout)
        return json.loads(lines[0])

    def build(self, extra=(), out=None, code=0, since=SINCE, until=UNTIL, model="m"):
        out = out or self.path("out")
        v = self.prog("build", ["--since", since, "--until", until, "--model", model, "--out", out, *extra], code)
        if code:
            return v
        self.assertEqual(v["status"], "ok")
        items = json.loads((Path(out) / "items.json").read_text())
        reqs = [json.loads(x) for x in (Path(out) / "requests.jsonl").read_text().splitlines()]
        return v, items, reqs, Path(out)

    def read(self, items, results, out=None, code=0):
        out = out or self.path("catalog.json")
        v = self.prog("read", ["--items", items, "--results", *results, "--out", out], code)
        if code:
            return v
        return v, json.loads(Path(out).read_text())

    def results(self, *lines):
        p = self.path("results.jsonl")
        p.write_text("".join(x + "\n" for x in lines))
        return p

    # The invented month.
    def month(self):
        self.add("intent", "i1", directory="/w/work-topic", status="confirmed")
        self.add("intent", "i-edu", directory="/w/edu-lessons", status="confirmed")
        self.add("intent", "i-repo", directory="/w/other", status="confirmed")
        self.add("unit", "u1", repository="o/platform", intent=oid("intent", "i1"), state="merged",
                 **{"class": "contract"}, lane="objective")
        self.add("unit", "u-edu", repository="o/edu-site", intent=oid("intent", "i-repo"), state="merged",
                 **{"class": "plain"}, lane="small")
        self.add("unit", "u-edu2", repository="o/academy-x", intent=oid("intent", "i-repo"), state="draft",
                 **{"class": "plain"}, lane="small")
        self.add("criterion", "c1", intent=oid("intent", "i1"), statement="It holds.", state="waived")
        # Requests: one in the window, one before, one of the Academy by its topic, one by its intent, one whose
        # subject is of another domain.
        self.add("request", "rq1", reading="Run the batch on the PC.", kind="order", topic="batch-host",
                 said_at="2026-11-20T10:00:00Z", status="current", route="intent", intent=oid("intent", "i1"),
                 words="the words " + SESSION_MARKER, session="sess-1")
        self.add("request", "rq-old", reading="Old.", kind="order", topic="t", said_at="2026-11-01T10:00:00Z",
                 status="current")
        self.add("request", "rq-edu", reading="Lesson plan " + ACADEMY_MARKER, kind="order", topic="edu-lessons",
                 said_at="2026-11-21T10:00:00Z", status="current")
        self.add("request", "rq-edu-intent", reading="Also " + ACADEMY_MARKER, kind="decision", topic="t",
                 said_at="2026-11-21T11:00:00Z", status="current", intent=oid("intent", "i-edu"))
        self.add("request", "rq-other-domain", reading="Mem " + ACADEMY_MARKER, kind="decision", topic="t",
                 said_at="2026-11-21T12:00:00Z", status="current", subject=oid("academy_memory", "m1"))
        # Reviews.
        self.add("review", "rv1", kind="page", verdict="repair", status="closed", closed_at="2026-11-22T10:00:00Z",
                 started_at="2026-11-22T09:00:00Z", unit=oid("unit", "u1"), report="/r/x.md",
                 prompt="/p/" + SESSION_MARKER)
        self.add("review", "rv-abandoned", kind="page", verdict="abandoned", status="closed",
                 closed_at="2026-11-22T10:00:00Z", unit=oid("unit", "u1"))
        self.add("review", "rv-edu", kind="page", verdict="accept", status="closed",
                 closed_at="2026-11-22T11:00:00Z", unit=oid("unit", "u-edu"))
        self.add("review", "rv-running", kind="page", status="running", unit=oid("unit", "u1"))
        # Findings: one beside the review, one dismissed, one of the Academy.
        self.add("finding", "f1", kind="incident", detector="ap-unit", summary="The check failed on the head.",
                 severity="act", state="open", first_seen_at="2026-11-22T09:30:00Z", unit=oid("unit", "u1"))
        self.add("finding", "f2", kind="lesson", detector="batch:mining", summary="Weak checks.", severity="info",
                 state="dismissed", reason="Known and planned.", ended_at="2026-11-23T10:00:00Z",
                 first_seen_at="2026-11-01T10:00:00Z")
        self.add("finding", "f-edu", kind="note", detector="x", summary="About " + ACADEMY_MARKER, severity="info",
                 state="closed", reason="r", ended_at="2026-11-23T11:00:00Z", subject=oid("unit", "u-edu"))
        # Holds.
        self.add("hold", "h1", effect="no deploy", until="the PC is back", status="lifted", lift_reason="Back.",
                 lifted_at="2026-11-24T10:00:00Z", subject=oid("unit", "u1"))
        self.add("hold", "h-active", effect="x", until="y", status="active", subject=oid("unit", "u1"))
        # A session event that must never be read.
        self.add("session_event", "se1", kind="prompt", text=SESSION_MARKER)
        self.add("agent_session", "as1", state="open", note=SESSION_MARKER)
        # Log rows.
        self.row("a-waive", "waive_criterion", "2026-11-25T10:00:00Z",
                 {"criterion": oid("criterion", "c1"), "by": oid("request", "rq1"), "reason": "Not needed now."},
                 [oid("criterion", "c1")])
        self.row("a-approve", "approve_unit", "2026-11-26T10:00:00Z",
                 {"unit": oid("unit", "u1"), "head": "a" * 40, "reason": "Checked the diff."}, [oid("unit", "u1")])
        self.row("a-approve-edu", "approve_unit", "2026-11-26T11:00:00Z",
                 {"unit": oid("unit", "u-edu"), "head": "b" * 40, "reason": ACADEMY_MARKER}, [oid("unit", "u-edu")])
        self.row("a-hold", "set_hold", "2026-11-27T10:00:00Z",
                 {"subject": oid("unit", "u1"), "effect": "no merge", "until": "review"}, [oid("hold", "a-hold")])
        self.row("a-hold-late", "set_hold", "2026-12-15T00:00:01Z",
                 {"subject": oid("unit", "u1"), "effect": "late", "until": "x"}, [oid("hold", "a-hold-late")])
        # Other actions on the same subjects: the cost.
        for n in range(4):
            self.row(f"a-u1-{n}", "record_head", f"2026-11-2{n}T12:00:00Z", {"unit": oid("unit", "u1")},
                     [oid("unit", "u1")])
        self.row("a-f2", "dismiss_finding", "2026-11-23T10:00:00Z", {"finding": oid("finding", "f2")},
                 [oid("finding", "f2")])
        self.row("a-other-domain", "record_head", "2026-11-23T10:00:00Z", {}, [oid("unit", "u1")],
                 domain="academy_memory")
        self.row("a-u1-before", "record_head", "2026-11-01T12:00:00Z", {}, [oid("unit", "u1")])

    KEYS = ["request:rq1", "review:rv1", "finding:f2", "hold_lift:h1", "waiver:a-waive", "approval:a-approve",
            "hold_set:a-hold"]

    def all_text(self, out):
        return "".join(p.read_text() for p in Path(out).iterdir())


class BuildTest(Case):
    def test_items_requests_and_counts(self):
        self.month()
        v, items, reqs, out = self.build()
        self.assertEqual(v, {"status": "ok", "items": 7, "requests": 1, "academy_skipped": 6, "scan_withheld": 0,
                             "over_max": 0, "out": str(out)})
        self.assertEqual([i["key"] for i in items["items"]], self.KEYS)
        self.assertEqual(set(items), {"job", "since", "until", "model", "tenth", "items"})
        self.assertEqual((items["job"], items["since"], items["until"], items["model"], items["tenth"]),
                         ("decisions", SINCE, UNTIL, "m", None))
        by = {i["key"]: i for i in items["items"]}
        for i in items["items"]:
            self.assertEqual(set(i), {"key", "kind", "at", "subject", "actions_on_subject", "request"})
            self.assertEqual(i["request"], reqs[0]["custom_id"])
        # Cost: the applied actions of the window whose edits name the subject, of the work domain only.
        self.assertEqual(by["review:rv1"]["subject"], "unit:u1")
        self.assertEqual(by["review:rv1"]["actions_on_subject"], 5)  # four record_head and approve_unit
        self.assertEqual(by["approval:a-approve"]["actions_on_subject"], 5)
        self.assertEqual(by["finding:f2"]["subject"], "finding:f2")
        self.assertEqual(by["finding:f2"]["actions_on_subject"], 1)
        self.assertEqual(by["waiver:a-waive"]["subject"], "criterion:c1")
        self.assertEqual(by["request:rq1"]["subject"], "intent:i1")
        self.assertEqual(by["hold_set:a-hold"]["subject"], "unit:u1")
        # The request line.
        r = reqs[0]
        self.assertEqual(set(r), {"custom_id", "params"})
        self.assertEqual(r["custom_id"], sha(LIB.canon(r["params"])))
        p = r["params"]
        self.assertEqual(set(p), {"model", "max_tokens", "system", "messages", "output_config"})
        self.assertEqual((p["model"], p["max_tokens"]), ("m", 8000))
        classify = json.loads((JOB / "classify.schema.json").read_text())
        self.assertEqual(p["output_config"], {"format": {"type": "json_schema", "schema": {
            "type": "object", "properties": {"items": {"type": "array", "items": classify}}, "required": ["items"],
            "additionalProperties": False}}})
        self.assertTrue(p["system"].startswith((JOB / "classify.md").read_text().rstrip("\n")))
        for area in AREAS:
            self.assertIn(f"\n{area}: ", p["system"])
        self.assertIn("approve_unit", p["system"])
        self.assertIn("sql_work_brief", p["system"])
        text = p["messages"][0]["content"]
        self.assertEqual(len(p["messages"]), 1)
        for k in self.KEYS:
            self.assertIn(f"key: {k}\n", text)
        self.assertIn("topic: batch-host", text)
        self.assertNotIn("Run the batch on the PC.", text)  # a request's reading is restricted
        self.assertIn("finding: The check failed on the head.", text)
        self.assertIn("disposition: dismissed", text)
        self.assertIn("until: the PC is back", text)
        self.assertIn("until: review", text)
        for restricted in ("Back.", "no deploy", "no merge", "lift_reason", "effect", "reading"):
            self.assertNotIn(restricted, text)  # a hold's effect and lift reason are restricted
        self.assertIn("criterion: It holds.", text)
        self.assertIn("reason: Checked the diff.", text)
        self.assertIn("unit_class: contract", text)
        self.assertNotIn("the words", text)  # a request's words are never sent
        # The Claude batch runner's offline input scan admits the file.
        runner = load("ap_batch_claude", REPO / "scripts" / "ap-batch-claude")
        self.assertIsNone(runner.scan_requests(out / "requests.jsonl"))
        self.assertNotIn("sess-1", text)

    def test_no_session_text_and_no_academy_text(self):
        self.month()
        v, items, reqs, out = self.build()
        text = self.all_text(out)
        self.assertNotIn(SESSION_MARKER, text)
        self.assertNotIn(ACADEMY_MARKER, text)
        for key in ("rq-edu", "rq-edu-intent", "rq-other-domain", "rv-edu", "f-edu", "a-approve-edu"):
            self.assertNotIn(key, text)
        for c in self.calls():
            self.assertIn(c["argv"][-1], ("search", "log"))
            if c["argv"][-1] == "search":
                self.assertNotIn(c["body"]["object_type"], ("session_event", "agent_session"))
                self.assertIs(c["body"].get("export"), True)
            else:
                self.assertNotIn("export", c["body"])
                if "action_type" in c["body"]:
                    self.assertIn(c["body"]["action_type"], ("waive_criterion", "approve_unit", "set_hold"))
                else:
                    self.assertNotIn("parameters", c["body"])
            self.assertEqual(c["env"], ["ONT_BIN"])

    def test_academy_by_each_rule(self):
        self.add("intent", "i-edu", directory="/w/edu-lessons", status="confirmed")
        self.add("intent", "i-repo", directory="/w/other", status="confirmed")
        self.add("unit", "u-edu", repository="o/edu-site", intent=oid("intent", "i-repo"), state="merged")
        cases = {
            "topic": dict(topic="edu-lessons"),
            "academy_topic": dict(topic="academy-notes"),
            "intent_dir": dict(intent=oid("intent", "i-edu")),
            "intent_repos": dict(intent=oid("intent", "i-repo")),
            "unit": dict(unit=oid("unit", "u-edu")),
            "domain": dict(subject=oid("academy_read", "r1")),
            "path_in_text": dict(record="/x/evals/lesson/y"),
        }
        for n, (name, extra) in enumerate(cases.items()):
            fields = {"reading": f"{ACADEMY_MARKER} {name}", "kind": "order", "topic": "t",
                      "said_at": f"2026-11-2{n}T10:00:00Z", "status": "current", **extra}
            self.add("request", f"rq-{name}", **fields)
        self.add("request", "rq-word", reading=ACADEMY_MARKER, kind="order", topic="see edu-lessons/plan.md",
                 said_at="2026-11-29T10:00:00Z", status="current")
        self.add("request", "rq-ok", reading="Plain.", kind="order", topic="t", said_at="2026-11-29T11:00:00Z",
                 status="superseded")
        self.row("a-x", "set_hold", "2026-11-27T10:00:00Z", {"subject": oid("unit", "u1"), "effect": ACADEMY_MARKER,
                                                              "until": "x"}, domain="academy_memory")
        v, items, reqs, out = self.build()
        self.assertEqual((v["items"], v["academy_skipped"]), (1, 9))
        self.assertEqual([i["key"] for i in items["items"]], ["request:rq-ok"])
        self.assertNotIn(ACADEMY_MARKER, self.all_text(out))

    def test_the_same_window_and_model_give_the_same_bytes(self):
        self.month()
        _, _, _, a = self.build()
        _, _, _, b = self.build()
        self.assertEqual((a / "requests.jsonl").read_bytes(), (b / "requests.jsonl").read_bytes())
        self.assertEqual((a / "items.json").read_bytes(), (b / "items.json").read_bytes())
        _, _, reqs, c = self.build(model="m2")
        self.assertNotEqual((a / "requests.jsonl").read_bytes(), (c / "requests.jsonl").read_bytes())
        self.assertEqual(oct((a / "requests.jsonl").stat().st_mode & 0o777), oct(0o600))

    def test_twenty_items_a_request_and_max_requests(self):
        for n in range(45):
            self.add("request", f"r{n:02}", reading=f"Reading {n}.", kind="order", topic="t",
                     said_at=f"2026-11-20T10:{n:02}:00Z", status="current")
        v, items, reqs, out = self.build()
        self.assertEqual((v["items"], v["requests"]), (45, 3))
        counts = [r["params"]["messages"][0]["content"].count("\nkey: ") + 0 for r in reqs]
        counts = [len(re.findall(r"^key: ", r["params"]["messages"][0]["content"], re.M)) for r in reqs]
        self.assertEqual(counts, [20, 20, 5])
        self.assertEqual([i["request"] for i in items["items"]],
                         [reqs[0]["custom_id"]] * 20 + [reqs[1]["custom_id"]] * 20 + [reqs[2]["custom_id"]] * 5)
        v, items, reqs, out = self.build(extra=["--max-requests", "2"])
        self.assertEqual((v["requests"], v["over_max"]), (2, 5))
        self.assertEqual([i["request"] for i in items["items"][40:]], [None] * 5)

    def test_tenth(self):
        self.month()
        _, whole, _, _ = self.build()
        seen = []
        for k in range(10):
            v, items, reqs, out = self.build(extra=["--tenth", str(k)])
            keys = [i["key"] for i in items["items"]]
            self.assertTrue(all(int(sha(x)[0], 16) % 10 == k for x in keys))
            self.assertEqual(items["tenth"], k)
            seen += keys
        self.assertEqual(sorted(seen), sorted(i["key"] for i in whole["items"]))

    def test_scan_withheld(self):
        # The input scan judges what is exported: a finding's reason with an address is withheld, one with a
        # placeholder address is sent; an address in a request's reading is restricted and never read at all.
        self.add("finding", "f-mail", kind="note", detector="x", summary="S.", severity="info", state="dismissed",
                 reason="Write to someone@mail.invalid.org now.", ended_at="2026-11-20T10:00:00Z")
        self.add("finding", "f-ok", kind="note", detector="x", summary="S.", severity="info", state="dismissed",
                 reason="Write to noreply@example.com.", ended_at="2026-11-20T11:00:00Z")
        self.add("request", "rq-mail", reading="Write to other@mail.invalid.org now.", kind="order", topic="t",
                 said_at="2026-11-20T12:00:00Z", status="current")
        v, items, reqs, out = self.build()
        self.assertEqual((v["items"], v["scan_withheld"]), (2, 1))
        self.assertEqual([i["key"] for i in items["items"]], ["finding:f-ok", "request:rq-mail"])
        text = self.all_text(out)
        self.assertNotIn("someone@", text)
        self.assertNotIn("other@", text)
        self.assertIn("noreply@example.com", text)

    def test_restricted_text_is_never_read(self):
        # Every restricted property holds the marker, and so does a set_hold row's effect: none reaches a file.
        self.month()
        st = self.state()
        for kind, props in RESTRICTED.items():
            for f in st["objects"].get(kind, {}).values():
                f.update({p: f"{RESTRICTED_MARKER} {kind}.{p}" for p in props})
        for row in st["rows"]:
            if row["action_type"] == "set_hold":
                row["parameters"]["effect"] = RESTRICTED_MARKER
        self.put(st)
        self.assertEqual(sorted(RESTRICTED), ["hold", "intent", "question", "request", "unit"])
        v, items, reqs, out = self.build()
        self.assertEqual([i["key"] for i in items["items"]], self.KEYS)
        self.assertNotIn(RESTRICTED_MARKER, self.all_text(out))
        text = reqs[0]["params"]["messages"][0]["content"]
        hold_set = next(i for i in text.split("\n\n") if i.startswith("key: hold_set:a-hold\n"))
        self.assertNotIn("effect", hold_set)
        self.assertIn("until: review", hold_set)
        # Every search asked the export projection; without it the fake would answer the marker.
        searches = [c["body"] for c in self.calls() if c["argv"][-1] == "search"]
        self.assertTrue(searches and all(s.get("export") is True for s in searches))

    def test_exportable_parameters(self):
        self.assertEqual(LIB.EXPORT, {"export": True})
        want = {"set_hold": {"subject", "until", "scope"}, "stop_unit": {"unit", "cause"},
                "lift_hold": {"hold", "owner_word"}, "waive_criterion": {"criterion", "by", "reason"},
                "approve_unit": {"unit", "head", "reason"}, "note_intent": {"intent"},
                "withdraw_question": {"question", "session"}}
        for action, params in want.items():
            self.assertEqual(LIB.exportable_parameters(SCHEMA, action), params, action)
        rr = LIB.exportable_parameters(SCHEMA, "record_request")
        self.assertTrue(rr and not rr & {"words", "reading"})
        self.assertEqual(rr, set(SCHEMA["action_types"]["record_request"]["parameters"]) - {"words", "reading"})
        # Fail closed: an action the schema does not declare, or a rule on an undeclared type.
        for action in ("no_such_action",):
            with self.assertRaises(LIB.Refuse) as e:
                LIB.exportable_parameters(SCHEMA, action)
            self.assertEqual(e.exception.answer, {"status": "schema_unreadable"})
        broken = json.loads(json.dumps(SCHEMA))
        broken["action_types"]["set_hold"]["rules"][0]["create_object"] = "nothing"
        with self.assertRaises(LIB.Refuse):
            LIB.exportable_parameters(broken, "set_hold")
        row = {"action_id": "a", "parameters": {"subject": 1, "effect": 2, "until": 3, "extra": 4}}
        self.assertEqual(LIB.scrub_parameters(row, LIB.exportable_parameters(SCHEMA, "set_hold")),
                         {"action_id": "a", "parameters": {"subject": 1, "until": 3}})

    def test_refusals(self):
        self.month()
        out = self.path("out")
        for since, until in (("2026-11-01", "2026-12-03"), ("2026-12-02", "2026-12-01"), ("2026-11-31", "2026-12-01"),
                              ("20261101", "2026-12-01")):
            self.assertEqual(self.build(out=out, code=2, since=since, until=until), {"status": "usage"})
        for extra in (["--tenth", "10"], ["--tenth", "x"], ["--max-tokens", "100"], ["--max-requests", "0"],
                      ["--store", ""], ["--bogus"]):
            self.assertEqual(self.build(extra=extra, out=out, code=2), {"status": "usage"})
        self.assertEqual(self.build(out=self.tmp / "edu-x" / "out", code=2), {"status": "academy_path"})
        self.assertEqual(self.build(extra=["--store", "/s/academy-store"], out=out, code=2), {"status": "academy_path"})
        self.assertFalse(out.exists())
        self.assertEqual(self.calls(), [])

    def test_store_failed(self):
        self.month()
        out = self.path("out")
        self.set(search_fails="hold")
        self.assertEqual(self.build(out=out, code=3), {"status": "store_failed"})
        self.set(search_fails=None, log_no_withheld=True)
        self.assertEqual(self.build(out=out, code=3), {"status": "store_failed"})
        self.assertFalse(out.exists())

    def test_store_is_passed_on(self):
        self.month()
        store = self.tmp / "store"
        self.build(extra=["--store", store])
        calls = self.calls()
        self.assertTrue(calls and all(c["argv"][:2] == ["--store", str(store)] for c in calls))


class ReadTest(Case):
    def built(self):
        self.month()
        return self.build()

    def test_catalog(self):
        v, items, reqs, out = self.built()
        cid = reqs[0]["custom_id"]
        answer = {"items": [
            entry("request:rq1", "choose_build_host", "host_placement", data=["host", "pc_free"],
                  logic="use sql_check_host", action="none", security="lead", fixed_rule=True),
            entry("review:rv1", "repair_page_after_review", "review_merge", data=["review.verdict"],
                  logic="read the report", action="close_unit_review", security="role verifier", fixed_rule=False),
            entry("finding:f2", "dismiss_known_finding", "next_held_owed", data=["known_list"], logic="by hand",
                  action="dismiss_finding", security="the user", fixed_rule=False),
            entry("hold_lift:h1", "choose_build_host", "host_placement", data=["pc_state"], logic="ping it",
                  action="lift_hold", security="lead", fixed_rule=True),
            entry("waiver:a-waive", "choose_build_host", "next_held_owed", data=["x"], logic="x",
                  action="none", security="nobody", fixed_rule=False),
            entry("approval:a-approve", "Bad Type", "review_merge"),           # not snake_case: unread
            entry("approval:a-approve", "approve_contract_head", "bogus_area"),  # area outside the list: unread
            entry("request:not-mine", "x"),                                      # not an item of the request
            entry("request:rq1", "second_answer_ignored"),
        ]}
        results = self.results(succeeded(cid, answer), "not json", succeeded("f" * 64, answer))
        v, cat = self.read(out / "items.json", [results])
        self.assertEqual(v["status"], "ok")
        self.assertEqual((v["items"], v["read"], v["unread"], v["unrequested"], v["types"]), (7, 5, 2, 0, 3))
        self.assertEqual(v["lines"], {"skipped": 1, "stale": 1, "duplicate": 0, "errored": 0, "refused": 0,
                                      "unreadable": 0, "read": 1})
        self.assertEqual(set(cat), {"job", "window", "model", "items", "read", "unread", "unrequested", "types",
                                    "top_repeated", "top_costly"})
        self.assertEqual(cat["window"], {"since": SINCE, "until": UNTIL})
        by = {t["decision_type"]: t for t in cat["types"]}
        host = by["choose_build_host"]
        self.assertEqual(set(host), {"decision_type", "area", "count", "cost", "fixed_rule_share", "holds",
                                     "examples"})
        self.assertEqual((host["area"], host["count"], host["fixed_rule_share"]), ("host_placement", 3, 0.667))
        self.assertEqual(host["examples"], ["request:rq1", "hold_lift:h1", "waiver:a-waive"])
        costs = {i["key"]: i["actions_on_subject"] for i in items["items"]}
        self.assertEqual(host["cost"], costs["request:rq1"] + costs["hold_lift:h1"] + costs["waiver:a-waive"])
        # data: host is an object type (1 of 3); logic: sql_check_host is a function (1 of 3); security: lead is a
        # grant role (2 of 3); action: none (0 of 3).
        self.assertEqual(host["holds"], {"data": False, "logic": False, "action": False, "security": True})
        review = by["repair_page_after_review"]
        self.assertEqual(review["holds"], {"data": True, "logic": False, "action": True, "security": True})
        dismiss = by["dismiss_known_finding"]
        self.assertEqual(dismiss["holds"], {"data": False, "logic": False, "action": True, "security": False})
        self.assertEqual(cat["top_repeated"], ["choose_build_host", "repair_page_after_review",
                                               "dismiss_known_finding"][:3])
        self.assertEqual(cat["top_costly"][0], max(cat["types"], key=lambda t: (t["cost"], t["count"]))["decision_type"])
        typed = {i["key"]: i["decision_type"] for i in cat["items"]}
        self.assertIsNone(typed["approval:a-approve"])
        self.assertEqual(typed["request:rq1"], "choose_build_host")

    def test_holds_marks_follow_the_schema(self):
        v, items, reqs, out = self.built()
        cid = reqs[0]["custom_id"]
        some_type = sorted(SCHEMA["object_types"])[0]
        some_prop = sorted(SCHEMA["object_types"]["unit"]["properties"])[0]
        fn = sorted(SCHEMA["functions"])[0]
        view = sorted(SCHEMA["views"])[0]
        role = sorted(g["role"] for g in SCHEMA["grants"] if g.get("role"))[0]
        action = sorted(SCHEMA["action_types"])[0]
        answer = {"items": [
            entry("request:rq1", "t_a", data=[some_type], logic=f"answer by {fn}", action=action, security=role),
            entry("review:rv1", "t_b", data=[f"unit.{some_prop}"], logic=f"the view {view}", action=f"`{action}`",
                  security=role.upper()),
            entry("finding:f2", "t_c", data=["no_such_thing", "unit.no_such_prop"], logic="ask the user",
                  action="no_such_action", security="no_such_role"),
        ]}
        v, cat = self.read(out / "items.json", [self.results(succeeded(cid, answer))])
        by = {t["decision_type"]: t["holds"] for t in cat["types"]}
        self.assertEqual(by["t_a"], {"data": True, "logic": True, "action": True, "security": True})
        self.assertEqual(by["t_b"], {"data": True, "logic": True, "action": True, "security": True})
        self.assertEqual(by["t_c"], {"data": False, "logic": False, "action": False, "security": False})

    def test_failed_lines_and_a_later_success(self):
        v, items, reqs, out = self.built()
        cid = reqs[0]["custom_id"]
        errored = json.dumps({"custom_id": cid, "result": {"type": "errored", "error": {}}})
        good = succeeded(cid, {"items": [entry("request:rq1", "a_b")]})
        v, cat = self.read(out / "items.json", [self.results(errored), self.results(good)])
        self.assertEqual((v["read"], v["lines"]["duplicate"], v["lines"]["read"]), (1, 1, 1))
        v, cat = self.read(out / "items.json", [self.results(succeeded(cid, text="{cut", stop="max_tokens"))])
        self.assertEqual((v["read"], v["unread"], v["lines"]["unreadable"]), (0, 7, 1))
        self.assertEqual(cat["types"], [])
        self.assertEqual((cat["top_repeated"], cat["top_costly"]), ([], []))

    def test_refusals(self):
        v, items, reqs, out = self.built()
        bad = self.path("items.json")
        bad.write_text("{}")
        res = self.results()
        self.assertEqual(self.read(bad, [res], code=2), {"status": "items_unreadable"})
        self.assertEqual(self.read(out / "items.json", [self.tmp / "none.jsonl"], code=2),
                         {"status": "results_unreadable"})
        self.assertEqual(self.read(out / "items.json", [res], out=self.tmp / "edu-c" / "c.json", code=2),
                         {"status": "academy_path"})
        self.assertEqual(self.prog("read", ["--items", out / "items.json"], code=2), {"status": "usage"})


class CompareTest(Case):
    def catalog(self, typed):
        p = self.path("catalog.json")
        p.write_text(json.dumps({"job": "decisions", "items": [{"key": k, "kind": "request", "decision_type": t,
                                                                "area": None} for k, t in typed.items()]}))
        return p

    def test_compare(self):
        a = self.catalog({"k1": "x", "k2": "y", "k3": "z", "k4": None, "k5": "x"})
        b = self.catalog({"k1": "x", "k2": "w", "k3": None, "k4": "x", "k6": "q"})
        v = self.prog("compare", [a, b])
        self.assertEqual(v, {"status": "ok", "items_both": 2, "types_a": 3, "types_b": 3, "items_type_differs": 1,
                             "types_differ": 4})
        bad = self.path("bad.json")
        bad.write_text("[]")
        self.assertEqual(self.prog("compare", [a, bad], code=2), {"status": "catalog_unreadable"})
        self.assertEqual(self.prog("compare", [a], code=2), {"status": "usage"})
        self.assertEqual(self.prog("compare", [a, "/x/edu-y/c.json"], code=2), {"status": "academy_path"})


class FilesTest(unittest.TestCase):
    def test_closed_form_and_areas(self):
        schema = json.loads((JOB / "classify.schema.json").read_text())
        members = {"key", "decision_type", "area", "data", "logic", "action", "security", "fixed_rule"}
        self.assertEqual(set(schema["properties"]), members)
        self.assertEqual(set(schema["required"]), members)
        self.assertIs(schema["additionalProperties"], False)
        self.assertEqual(schema["properties"]["area"]["enum"], AREAS)
        self.assertEqual(AREAS, ["next_held_owed", "host_placement", "account_model_quota", "release_install_use",
                                 "storage_backup", "review_merge", "request_routing", "security_identity", "other"])
        self.assertEqual(schema["properties"]["data"], {"type": "array", "items": {"type": "string"},
                                                        "description": schema["properties"]["data"]["description"]})
        self.assertEqual(schema["properties"]["fixed_rule"]["type"], "boolean")
        readme = (JOB / "README.md").read_text()
        section = readme.split("## The closed form")[1].split("\n## ")[0]
        self.assertEqual(re.findall(r"^- `([a-z_]+)`$", section, re.M), AREAS)
        for name in ("build", "read", "compare"):
            p = JOB / name
            self.assertEqual(p.stat().st_mode & 0o777, 0o755, name)
            self.assertEqual(p.read_text().splitlines()[0], "#!/usr/bin/env -S python3 -I -B")

    def test_sources_hold_no_network_and_no_host_path(self):
        files = [*JOB.iterdir(), REPO / "ci" / "test_batch_decisions.py"]
        banned = re.compile(r"^\s*(import|from)\s+(urllib|http|socket|ssl|asyncio|requests|httpx|anthropic)\b", re.M)
        for p in files:
            if not p.is_file():
                continue
            text = p.read_text()
            if p.suffix in (".py", ""):
                self.assertIsNone(banned.search(text), p.name)
            self.assertNotIn("/var/lib/" + "agent-platform/store", text, p.name)
            self.assertNotIn("/ho" + "me/", text, p.name)
        # The programs read the store only: no call of the engine names apply.
        for p in JOB.iterdir():
            if p.is_file() and p.suffix in (".py", ""):
                self.assertNotIn('"apply"', p.read_text(), p.name)


if __name__ == "__main__":
    unittest.main()
