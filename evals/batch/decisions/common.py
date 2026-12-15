"""What the three programs of the decision job share beyond lib: the window, the schema's names, the reads of the
store, the Academy test, the items, the request text, the reading of the answers and the catalog's form.

The programs load this file by its path and then set `L`, the lib they loaded (evals/batch/lib.py), so that both
use one `Refuse`. The standard library only; no socket, no model. Contract: evals/batch/decisions/README.md.
"""
import argparse
import collections
import datetime
import importlib.machinery
import importlib.util
import json
import os
import re

L = None  # evals/batch/lib.py, set by the program that loads this file

HERE = os.path.dirname(os.path.abspath(__file__))
REPO = os.path.normpath(os.path.join(HERE, "..", "..", ".."))
SCHEMA = os.path.join(REPO, "ontology", "work.schema.json")
RUNNER = os.path.join(REPO, "scripts", "ap-batch-claude")
JOB = "decisions"
DOMAIN = "work"
PER_REQUEST = 20
KINDS = ("request", "review", "finding", "hold_lift", "waiver", "approval", "hold_set")
LOG_KINDS = (("waive_criterion", "waiver"), ("approve_unit", "approval"), ("set_hold", "hold_set"))
DATE = re.compile(r"^[0-9]{4}-[0-9]{2}-[0-9]{2}$")
SNAKE = re.compile(r"^[a-z][a-z0-9]*(?:_[a-z0-9]+){0,5}$")
TOKEN = re.compile(r"[\s`'\"(),;:<>\[\]{}|]+")
NAME = re.compile(r"[a-z][a-z0-9_]*")
FINDINGS_PER_REVIEW = 5


class Parser(argparse.ArgumentParser):
    def error(self, message):
        raise L.Refuse("usage")


def integer(text, low, high):
    if not isinstance(text, str) or not re.fullmatch(r"[0-9]+", text) or not low <= int(text) <= high:
        raise L.Refuse("usage")
    return int(text)


def window(since, until):
    """(since, until, the day after until); `usage` unless both are dates, since is not after until and they are at
    most 31 days apart."""
    try:
        if not DATE.match(since) or not DATE.match(until):
            raise ValueError
        a, b = datetime.date.fromisoformat(since), datetime.date.fromisoformat(until)
    except (ValueError, TypeError):
        raise L.Refuse("usage")
    if a > b or (b - a).days > 31:
        raise L.Refuse("usage")
    return since, until, (b + datetime.timedelta(days=1)).isoformat()


def in_window(at, since, until):
    return isinstance(at, str) and since <= at[:10] <= until


def load_json(name):
    with open(os.path.join(HERE, name), encoding="utf-8") as f:
        return json.load(f)


def load_text(name):
    with open(os.path.join(HERE, name), encoding="utf-8") as f:
        return f.read()


def load_scanner():
    """The input scan of the Claude batch runner, loaded by its path (its module code only defines names)."""
    loader = importlib.machinery.SourceFileLoader("ap_batch_claude", RUNNER)
    mod = importlib.util.module_from_spec(importlib.util.spec_from_loader("ap_batch_claude", loader))
    loader.exec_module(mod)
    return mod.scan_items


# The schema's names.
class Vocab:
    """The names ontology/work.schema.json declares: object types and their properties, action types, functions,
    views and the roles of its grants."""

    def __init__(self, schema):
        objects = schema.get("object_types")
        if not isinstance(objects, dict):
            raise ValueError
        self.types = {t: sorted((o.get("properties") or {}).keys()) for t, o in objects.items()}
        self.properties = {p for ps in self.types.values() for p in ps}
        self.actions = set(schema.get("action_types") or {})
        self.functions = set(schema.get("functions") or {})
        self.views = set(schema.get("views") or {})
        self.roles = {g["role"] for g in schema.get("grants") or [] if isinstance(g, dict) and isinstance(g.get("role"), str)}
        self.enums = {k: v.get("enum") for k, v in (schema.get("value_types") or {}).items() if isinstance(v, dict)}
        # The parameters that set a property marked `restricted: true`: dropped from every log row (README.md).
        self.restricted = L.restricted_parameters(schema)

    def enum(self, name):
        values = self.enums.get(name)
        if not isinstance(values, list) or not values:
            raise ValueError
        return values

    def text(self):
        """The names, as the system prompt lists them."""
        lines = ["Object types, each with its properties:"]
        lines += [f"- {t}: {', '.join(ps)}" for t, ps in sorted(self.types.items())]
        lines.append("Action types: " + ", ".join(sorted(self.actions)))
        lines.append("Functions: " + ", ".join(sorted(self.functions)))
        lines.append("Views: " + ", ".join(sorted(self.views)))
        lines.append("Roles: " + ", ".join(sorted(self.roles)))
        return "\n".join(lines)

    # The marks, decided by program.
    def holds_data(self, names):
        for n in names:
            n = normal(n)
            if n in self.types or n in self.properties:
                return True
            t, _, p = n.partition(".")
            if p and t in self.types and p in self.types[t]:
                return True
        return False

    def holds_logic(self, logic):
        return any(t in self.functions or t in self.views for t in NAME.findall(logic.lower()))

    def holds_action(self, action):
        return normal(action) in self.actions

    def holds_security(self, role):
        r = normal(role)
        if r.startswith("role "):
            r = r[5:].strip()
        return r in self.roles


def normal(text):
    return text.strip().strip("`").strip().lower()


def load_vocab():
    try:
        with open(SCHEMA, encoding="utf-8") as f:
            return Vocab(json.load(f))
    except (OSError, ValueError, AttributeError, TypeError, KeyError):
        raise L.Refuse("schema_unreadable")


# The store.
# Every search is an export read: no property marked `restricted: true` comes back (evals/batch/README.md,
# "Restricted properties").
EXPORT = {"export": True}


def store_failed():
    return L.Refuse("store_failed", exit_code=3)


def search(engine, object_type, where):
    found = engine.search(object_type, where, EXPORT)
    if found is None:
        raise store_failed()
    return dict(found)


def log_rows(engine, query):
    """Every row of `ont log` for `query`, every page; `store_failed` for an answer that is not ok, has no `rows` or
    `withheld`, or gives a continuation twice."""
    q = dict(query)
    rows, seen = [], set()
    while True:
        v, ok = engine.call(["log"], q)
        r = v.get("result") if isinstance(v, dict) else None
        if not ok or v.get("status") != "ok" or not isinstance(r, dict):
            raise store_failed()
        if not isinstance(r.get("rows"), list) or not isinstance(r.get("withheld"), int) \
                or isinstance(r.get("withheld"), bool):
            raise store_failed()
        rows.extend(r["rows"])
        c = r.get("continuation")
        if c is None:
            return rows
        token = json.dumps(c, sort_keys=True)
        if token in seen:
            raise store_failed()
        seen.add(token)
        q["continuation"] = c


def ref(value):
    """(object_type, native_key) of a reference value, or None."""
    if isinstance(value, dict) and isinstance(value.get("object_type"), str) \
            and isinstance(value.get("native_key"), str) and value["native_key"]:
        return value["object_type"], value["native_key"]
    return None


class Store:
    """What the builder reads: the objects by type and the log rows of the window."""

    def __init__(self, engine, vocab, since, after):
        def all_of(object_type, prop, value_type):
            return search(engine, object_type, [{"in": [prop, vocab.enum(value_type)]}])

        self.requests = all_of("request", "status", "request_status")
        self.reviews = search(engine, "review", [{"eq": ["status", "closed"]}])
        self.findings = all_of("finding", "state", "finding_state")
        self.holds = search(engine, "hold", [{"eq": ["status", "lifted"]}])
        self.units = all_of("unit", "state", "unit_state")
        self.intents = all_of("intent", "status", "intent_status")
        self.criteria = all_of("criterion", "state", "criterion_state")
        bounds = {"outcome": "applied", "since": since + "T00:00:00Z", "until": after + "T00:00:00Z", "limit": 1000}
        self.rows = {}
        for action, _ in LOG_KINDS:
            rows = log_rows(engine, {"action_type": action, **bounds, "parameters": True})
            for row in rows:
                params = row.get("parameters") if isinstance(row, dict) else None
                if not isinstance(params, dict) or not isinstance(row.get("action_id"), str) \
                        or not isinstance(row.get("submitted_at"), str):
                    raise store_failed()
            self.rows[action] = [{**row, "parameters": L.without_restricted(row["parameters"], action,
                                                                            vocab.restricted)} for row in rows]
        # Every applied action of the window, without parameters: only the objects its edits name are counted.
        self.touches = collections.Counter()
        for row in log_rows(engine, bounds):
            if not isinstance(row, dict) or row.get("domain") not in (None, DOMAIN):
                continue
            edits = row.get("edits") if isinstance(row.get("edits"), list) else []
            named = {ref(e.get("id")) for e in edits if isinstance(e, dict)}
            for r in named - {None}:
                self.touches[r] += 1


# The Academy.
class Academy:
    """Whether an item is the Academy's: an intent of the Academy (its directory, or every unit of it that names a
    repository naming one of the Academy), a repository, directory, topic, path or word of the Academy, or an
    object of a domain other than work."""

    def __init__(self, vocab, store):
        self.vocab, self.s = vocab, store
        repos = {}
        for f in store.units.values():
            ik, repo = ref(f.get("intent")), f.get("repository")
            if ik and isinstance(repo, str) and repo:
                repos.setdefault(ik[1], []).append(repo)
        self.repos = repos

    @staticmethod
    def text(*texts):
        for t in texts:
            if isinstance(t, str) and (L.is_academy(t) or any(L.is_academy(w) for w in TOKEN.split(t) if w)):
                return True
        return False

    def intent(self, key):
        directory = (self.s.intents.get(key) or {}).get("directory")
        if isinstance(directory, str) and L.is_academy(directory):
            return True
        repos = self.repos.get(key, [])
        return bool(repos) and all(L.is_academy(r) for r in repos)

    def ref(self, value, depth=0):
        r = ref(value) if isinstance(value, dict) else value
        if r is None:
            return False
        kind, key = r
        if kind not in self.vocab.types:
            return True  # an object of another domain
        if depth > 4:
            return False
        if kind == "intent":
            return self.intent(key)
        f = {"unit": self.s.units, "finding": self.s.findings, "criterion": self.s.criteria,
             "request": self.s.requests, "review": self.s.reviews, "hold": self.s.holds}.get(kind, {}).get(key)
        if f is None:
            return False
        if self.text(f.get("repository"), f.get("topic"), f.get("record"), f.get("report"), f.get("directory")):
            return True
        return any(self.ref(f.get(p), depth + 1) for p in ("intent", "unit", "finding", "subject"))


# The items.
def subject_text(r):
    return f"{r[0]}:{r[1]}" if r else None


def first_ref(fields, *names):
    for n in names:
        r = ref(fields.get(n))
        if r:
            return r
    return None


def make_items(store, academy, since, until):
    """Every item of the window as {key, kind, at, subject, fields, academy}, in the order of time, then key.
    `fields` are the (name, value) pairs the request names; an item of the Academy keeps none."""
    items = []
    s = store

    def add(kind, native, at, subject, refs, texts, fields):
        is_academy = s_academy(refs, texts)
        items.append({"key": f"{kind}:{native}", "kind": kind, "at": at, "subject": subject,
                      "academy": is_academy, "fields": [] if is_academy else fields})

    def s_academy(refs, texts):
        return academy.text(*texts) or any(academy.ref(r) for r in refs)

    def unit_words(unit):
        u = s.units.get(unit[1]) if unit and unit[0] == "unit" else None
        u = u or {}
        return [("unit_class", u.get("class")), ("unit_lane", u.get("lane"))]

    for nk, f in sorted(s.requests.items()):
        if not in_window(f.get("said_at"), since, until):
            continue
        refs = [f.get(p) for p in ("intent", "unit", "finding", "subject")]
        add("request", nk, f["said_at"], first_ref(f, "subject", "unit", "finding", "intent"), refs,
            [f.get("topic"), f.get("record"), f.get("reading")],
            [("request_kind", f.get("kind")), ("status", f.get("status")), ("route", f.get("route")),
             ("reading", f.get("reading"))])

    for nk, f in sorted(s.reviews.items()):
        if f.get("status") != "closed" or not in_window(f.get("closed_at"), since, until):
            continue
        if f.get("verdict") == "abandoned" or f.get("carried_from") is not None:
            continue
        unit, intent = ref(f.get("unit")), ref(f.get("intent"))
        summaries = []
        for fk, g in sorted(s.findings.items(), key=lambda kv: (str(kv[1].get("first_seen_at")), kv[0])):
            seen = g.get("first_seen_at")
            if not in_window(seen, since, until) or seen > f["closed_at"]:
                continue
            mine = (unit and unit in (ref(g.get("unit")), ref(g.get("subject")))) or \
                (not unit and intent and intent == ref(g.get("intent")))
            if not mine or not isinstance(g.get("summary"), str):
                continue
            if academy.text(g.get("summary"), g.get("detector")) or \
                    any(academy.ref(g.get(p)) for p in ("unit", "intent", "subject")):
                continue
            summaries.append(("finding", g["summary"]))
        add("review", nk, f["closed_at"], unit or intent, [f.get("unit"), f.get("intent")],
            [f.get("repository"), f.get("report")],
            [("review_kind", f.get("kind")), ("verdict", f.get("verdict")), *unit_words(unit),
             *summaries[:FINDINGS_PER_REVIEW]])

    for nk, f in sorted(s.findings.items()):
        if f.get("state") not in ("dismissed", "closed") or not in_window(f.get("ended_at"), since, until):
            continue
        add("finding", nk, f["ended_at"], ("finding", nk), [f.get(p) for p in ("unit", "intent", "subject")],
            [f.get("summary"), f.get("reason"), f.get("detector"), f.get("evidence")],
            [("finding_kind", f.get("kind")), ("detector", f.get("detector")), ("severity", f.get("severity")),
             ("disposition", f.get("state")), ("summary", f.get("summary")), ("reason", f.get("reason"))])

    for nk, f in sorted(s.holds.items()):
        if f.get("status") != "lifted" or not in_window(f.get("lifted_at"), since, until):
            continue
        subject = first_ref(f, "subject", "unit", "intent")
        add("hold_lift", nk, f["lifted_at"], subject, [f.get(p) for p in ("subject", "unit", "intent")],
            [f.get("effect"), f.get("until"), f.get("scope"), f.get("lift_reason")],
            [("subject_type", subject[0] if subject else None), ("effect", f.get("effect")),
             ("until", f.get("until")), ("scope", f.get("scope")), ("lift_reason", f.get("lift_reason"))])

    for action, kind in LOG_KINDS:
        for row in s.rows[action]:
            at, p = row["submitted_at"], row["parameters"]
            if not in_window(at, since, until):
                continue
            if row.get("domain") not in (None, DOMAIN):
                items.append({"key": f"{kind}:{row['action_id']}", "kind": kind, "at": at, "subject": None,
                              "academy": True, "fields": []})
                continue
            if kind == "waiver":
                crit = ref(p.get("criterion"))
                statement = (s.criteria.get(crit[1]) or {}).get("statement") if crit else None
                add(kind, row["action_id"], at, crit, [p.get("criterion"), p.get("by")],
                    [statement, p.get("reason")], [("criterion", statement), ("reason", p.get("reason"))])
            elif kind == "approval":
                unit = ref(p.get("unit"))
                add(kind, row["action_id"], at, unit, [p.get("unit")], [p.get("reason")],
                    [*unit_words(unit), ("reason", p.get("reason"))])
            else:
                subject = ref(p.get("subject"))
                add(kind, row["action_id"], at, subject, [p.get("subject")],
                    [p.get("effect"), p.get("until"), p.get("scope")],
                    [("subject_type", subject[0] if subject else None), ("effect", p.get("effect")),
                     ("until", p.get("until")), ("scope", p.get("scope"))])
    items.sort(key=lambda i: (i["at"], i["key"]))
    return items


def tenth_of(key):
    return int(L.sha256(key)[0], 16) % 10


# The request.
LIMITS = {"reading": 1000, "reason": 1000, "summary": 300, "finding": 300, "criterion": 300, "lift_reason": 300,
          "effect": 300, "until": 300, "scope": 200}


def block(item):
    """The text of one item in a request: its key, its kind, then one line per field, `none` where absent."""
    lines = [f"key: {item['key']}", f"kind: {item['kind']}"]
    for name, value in item["fields"]:
        if isinstance(value, bool) or value is None or value == "":
            text = "none"
        else:
            text = L.cut(L.plain(str(value)), LIMITS.get(name, 120)).strip() or "none"
        lines.append(f"{name}: {text}")
    return "\n".join(lines)


def system_text(vocab):
    areas = "\n".join(f"{a['area']}: {a['means']}" for a in load_json("areas.json"))
    return (load_text("classify.md").rstrip("\n") + "\n\n" + areas + "\n\nThe store's names:\n" + vocab.text()
            + "\n")


def answer_schema():
    """The output schema of one request: an object whose `items` is an array of the closed form."""
    return {"type": "object", "properties": {"items": {"type": "array", "items": load_json("classify.schema.json")}},
            "required": ["items"], "additionalProperties": False}


def request_params(model, max_tokens, system, blocks, schema):
    text = (f"Classify each of the following {len(blocks)} decision records; answer one entry per record, "
            "with its key.\n\n" + "\n\n".join(blocks))
    return {"model": model, "max_tokens": max_tokens, "system": system,
            "messages": [{"role": "user", "content": text}],
            "output_config": {"format": {"type": "json_schema", "schema": schema}}}


# The reading of answers.
LOOSE = {"type": "object", "properties": {"items": {"type": "array"}}, "required": ["items"]}


def well_formed(entry, schema):
    """Whether one entry of an answer is of the closed form, its decision_type snake_case of at most six words."""
    return L.valid(entry, schema) and bool(SNAKE.match(entry["decision_type"]))
