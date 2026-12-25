"""What the four programs of the design suite share: the reads from Git's objects at one commit, the answer and judge
requests in the line form of each family, the reading of result lines of both forms, the canonical answer line, the
resolution of a citation in the corpus at its pinned commit and the record of a run.

The programs load this file by its path and then set `L` (evals/batch/lib.py) and `E` (evals/batch/evals/common.py),
so that all of them use one `Refuse`. The standard library only; no socket, no model. Contract:
evals/batch/design/README.md and specs/evals/ontology.md R13 to R16.
"""
import json
import re

L = None  # evals/batch/lib.py, set by the program that loads this file
E = None  # evals/batch/evals/common.py, set by the program that loads this file

SUITE = "oec-design-briefs"
AGENT = "batch-design"
CLIENT = "batch-design"
# The role the record claims: `record_eval_run` is held by `lead` and `measure` (specs/ap/roles.md R2); the role
# `api` was retired in schema version 29.
ROLE = "measure"
PREFIX = "od-"
DESIGN = "evals/ontology-design"
INDEX = DESIGN + "/index.json"
SKILL = "content/skills/ontology-engineering"
PIN = "ci/corpus-pin.txt"
PROMPTS = "evals/batch/design"
ANSWER_PROMPT = PROMPTS + "/answer.md"
JUDGE_PROMPT = PROMPTS + "/judge.md"
DEFAULT_CORPUS = "/root/workspace/external/reference-docs"
CONSTRUCTS = ("object type", "property", "link type", "action type", "function", "view", "grant")
MODEL = re.compile(r"^(claude|gemini)-[a-z0-9][a-z0-9.-]{0,56}$")
ID = re.compile(r"^[a-z0-9][a-z0-9-]{0,99}$")
# The default of the judge's own token limit (`judge --judge-max-tokens`): a Gemini judge's thinking counts
# against maxOutputTokens, and 2000 cut a third of the verdicts of the first baseline.
JUDGE_MAX_TOKENS = 8000
MAX_TOKENS = 8000
# The thinking level of a gemini-* request: the answers' (`--thinking-level`) and a Gemini judge's
# (`--judge-thinking-level`), both default `low`. Vertex refuses a thinking budget for the gemini-4 models ("Use
# thinking level instead"), so a Gemini request carries thinkingConfig.thinkingLevel, and since thinking counts
# against maxOutputTokens, maxOutputTokens is SUBMIT_CAP, the default of scripts/ap-batch-vertex. A claude-* request does
# not carry it.
LEVELS = ("minimal", "low", "medium", "high")
THINKING_LEVEL = "low"
JUDGE_THINKING_LEVEL = "low"
SUBMIT_CAP = 8192
CORRECT_POINTS = 7
CACHE = {"type": "ephemeral", "ttl": "1h"}
CUT = "cut"
MAX_RETRY = 16000
COUNT_WORDS = ("read", "refused", "errored", "unreadable", "stale", "duplicate", "skipped")
JUDGE_SCHEMA = {
    "type": "object",
    "properties": {
        "points": {"type": "integer"},
        "failing_choice": {"type": "boolean"},
        "reason": {"type": "string"},
    },
    "required": ["points", "failing_choice", "reason"],
    "additionalProperties": False,
}
# The same schema in the form of Vertex's responseSchema.
VERTEX_SCHEMA = {
    "type": "OBJECT",
    "properties": {
        "points": {"type": "INTEGER"},
        "failing_choice": {"type": "BOOLEAN"},
        "reason": {"type": "STRING"},
    },
    "required": ["points", "failing_choice", "reason"],
}
CITE = r"palantir/[A-Za-z0-9_.-]+(?:/[A-Za-z0-9_.-]+)*\.md:[0-9]+-[0-9]+"
ANSWER_LINE = re.compile(
    r"^ANSWER construct=(" + "|".join(CONSTRUCTS) + r"); name=([a-z][a-z0-9]*(?:_[a-z0-9]+)*); "
    r"cite=(" + CITE + r"(?:," + CITE + r")*); engine=(\S(?:[^;]*\S)?)$")


def family(model):
    """`claude` or `gemini`; `unknown_model` for any other prefix, `usage` for a malformed id of either."""
    if not isinstance(model, str) or not model.startswith(("claude-", "gemini-")):
        raise L.Refuse("unknown_model")
    if not MODEL.match(model):
        raise L.Refuse("usage")
    return model.split("-", 1)[0]


def limits(model, max_tokens, level, default_level=THINKING_LEVEL, default_max=MAX_TOKENS, high=8000):
    """(max_tokens, level) of a request of `model` from the options' texts (None when not given). The level is one of
    LEVELS and the limit 1024..`high` (8000; 16000 where a retry's keys at twice the limit are read) for either
    family (`usage` otherwise); the level is read for a gemini-* id only, the limit for a claude-* id only: a
    gemini-* request's maxOutputTokens is SUBMIT_CAP."""
    lv = default_level if level is None else level
    if lv not in LEVELS:
        raise L.Refuse("usage")
    m = E.integer(str(default_max) if max_tokens is None else max_tokens, 1024, high)
    if family(model) == "claude":
        return m, lv
    return SUBMIT_CAP, lv


# Git at one commit.
class Repo:
    """The clone at one commit, read from Git's objects only (evals/batch/evals/common.py Clone)."""

    def __init__(self, path, rev):
        self.clone = E.Clone(path, rev)
        self.commit = self.clone.commit
        self.read = {}

    def blob(self, path):
        """The bytes of a tracked path; `academy_path` for a path of the Academy, `repo_unreadable` when absent."""
        L.refuse_academy(path)
        if path not in self.read:
            self.read[path] = self.clone.blobs([path])[0]
        return self.read[path]

    def text(self, path):
        try:
            return self.blob(path).decode("utf-8")
        except UnicodeDecodeError:
            raise L.Refuse("repo_unreadable")

    def tree(self, prefix):
        """The paths of the regular files below `prefix`, sorted as bytes; an Academy path is not listed."""
        out = self.clone.git(["ls-tree", "-r", "-z", "--full-tree", self.commit, "--", prefix])
        if out is None:
            raise L.Refuse("repo_unreadable")
        found = []
        for entry in out.split(b"\0"):
            if not entry:
                continue
            meta, _, name = entry.partition(b"\t")
            parts = meta.split(b" ")
            if len(parts) != 3 or parts[1] != b"blob" or parts[0] not in (b"100644", b"100755"):
                continue
            path = name.decode("utf-8", "surrogateescape")
            if not L.is_academy(path):
                found.append(path)
        if not found:
            raise L.Refuse("repo_unreadable")
        return sorted(found, key=lambda p: p.encode("utf-8", "surrogateescape"))


def front_matter(text):
    """(the fields of the front matter, the body after it); ({}, text) when there is none."""
    if not text.startswith("---\n"):
        return {}, text
    head, sep, body = text[4:].partition("\n---\n")
    if not sep:
        return {}, text
    fields = {}
    for line in head.splitlines():
        k, colon, v = line.partition(": ")
        if colon:
            fields[k] = v
    return fields, body


def cases(repo):
    """The rows of the index at the commit, by id: [{"id","construct","brief","rubric"}]. `repo_unreadable` for an
    index of another form."""
    try:
        rows = json.loads(repo.text(INDEX))
    except ValueError:
        raise L.Refuse("repo_unreadable")
    if not isinstance(rows, list) or not rows:
        raise L.Refuse("repo_unreadable")
    out, seen = [], set()
    for row in rows:
        if not isinstance(row, dict):
            raise L.Refuse("repo_unreadable")
        cid = row.get("id")
        if not isinstance(cid, str) or not ID.match(cid) or cid in seen or row.get("construct") not in CONSTRUCTS \
                or row.get("brief") != "briefs/%s.md" % cid or row.get("rubric") != "rubrics/%s.md" % cid:
            raise L.Refuse("repo_unreadable")
        seen.add(cid)
        out.append({"id": cid, "construct": row["construct"], "brief": DESIGN + "/" + row["brief"],
                    "rubric": DESIGN + "/" + row["rubric"]})
    return sorted(out, key=lambda r: r["id"])


def labelled(repo, paths):
    """The files, each under one line `=== <repository path> ===`."""
    parts = []
    for p in paths:
        body = repo.text(p)
        parts.append("=== %s ===\n%s%s" % (p, body, "" if body.endswith("\n") else "\n"))
    return "".join(parts)


def answer_system(repo):
    """The method (every file of the skill at the commit) and then the answer prompt, which asks for the canonical
    answer line first and last and whose last line is its form."""
    return labelled(repo, repo.tree(SKILL)) + "\n" + repo.text(ANSWER_PROMPT).rstrip("\n") + "\n"


def brief_user(repo, case):
    """The brief's body without its front matter (which names the construct)."""
    _, body = front_matter(repo.text(case["brief"]))
    return body.strip("\n") + "\n"


def rubric_text(repo, case):
    _, body = front_matter(repo.text(case["rubric"]))
    return body.strip("\n") + "\n"


# The requests of each family.
def request_of(model, max_tokens, system, user, schema=False, thinking_level=THINKING_LEVEL):
    """(the body whose key is taken, the line without its key). Claude: Message Batches `params` (the thinking
    level is not read); Gemini: the Vertex `request` (the model is given at submission, so the key's body also
    names it), whose maxOutputTokens is SUBMIT_CAP and whose thinkingConfig names the thinking level (`max_tokens`
    is not read)."""
    if family(model) == "claude":
        params = {"model": model, "max_tokens": max_tokens,
                  "system": [{"type": "text", "text": system, "cache_control": dict(CACHE)}],
                  "messages": [{"role": "user", "content": user}]}
        if schema:
            params["output_config"] = {"format": {"type": "json_schema", "schema": JUDGE_SCHEMA}}
        return params, params
    config = {"maxOutputTokens": SUBMIT_CAP, "thinkingConfig": {"thinkingLevel": thinking_level}}
    if schema:
        config["responseMimeType"] = "application/json"
        config["responseSchema"] = VERTEX_SCHEMA
    request = {"contents": [{"role": "user", "parts": [{"text": user}]}],
               "systemInstruction": {"parts": [{"text": system}]}, "generationConfig": config}
    return {"model": model, "request": request}, request


def line(model, key, body):
    if family(model) == "claude":
        return L.canon({"custom_id": key, "params": body})
    return L.canon({"key": key, "request": body})


def answer_requests(repo, model, samples, max_tokens, thinking_level=THINKING_LEVEL):
    """[(case, sample, key, line)] by case id, then sample: the key is the SHA-256 of [params, s]."""
    system = answer_system(repo)
    out = []
    for case in cases(repo):
        keyed, body = request_of(model, max_tokens, system, brief_user(repo, case), thinking_level=thinking_level)
        for s in range(1, samples + 1):
            k = L.sha256(L.canon([keyed, s]))
            out.append((case, s, k, line(model, k, body)))
    return out


def judge_user(rubric, answer):
    return "Rubric:\n" + rubric.rstrip("\n") + "\n\nAnswer:\n" + answer.rstrip("\n") + "\n"


def judge_request(repo, judge_model, case, answer_key, answer_text, system=None, max_tokens=JUDGE_MAX_TOKENS,
                  thinking_level=JUDGE_THINKING_LEVEL):
    """(key, line). The key is the SHA-256 of [the request without the judge's model, the answer's key], so that
    `score` finds it from the answers, the judge's token limit and (Gemini) its thinking level alone (both are in
    the request); nothing in the request names the brief, the answering model or the sample."""
    system = system if system is not None else repo.text(JUDGE_PROMPT)
    keyed, body = request_of(judge_model, max_tokens, system, judge_user(rubric_text(repo, case), answer_text),
                             schema=True, thinking_level=thinking_level)
    plain = dict(body)
    plain.pop("model", None)
    k = L.sha256(L.canon([plain, answer_key]))
    return k, line(judge_model, k, body)


def judge_key(repo, judge_family, case, answer_key, answer_text, system, max_tokens=JUDGE_MAX_TOKENS,
              thinking_level=JUDGE_THINKING_LEVEL):
    stand_in = "claude-x" if judge_family == "claude" else "gemini-x"
    return judge_request(repo, stand_in, case, answer_key, answer_text, system, max_tokens, thinking_level)[0]


# The result lines of both forms.
def result_of(text):
    """(key, how, text) of one line, or None when it is no result line. `how` is `read`, `errored`, `refused`,
    `unreadable` or `cut` (a Message Batches answer whose stop reason is max_tokens: unmeasured, not incorrect). A Message Batches line (`custom_id`, `result`) or a Vertex prediction line (`key`, `response` or a
    non-empty `status`)."""
    try:
        v = json.loads(text)
    except ValueError:
        return None
    if not isinstance(v, dict):
        return None
    if "custom_id" in v:
        parsed = L.result_line(text)
        if parsed is None:
            return None
        how, answer = E.free_answer(parsed[1])
        if how == "unreadable" and parsed[1]["type"] == "succeeded" \
                and parsed[1]["message"].get("stop_reason") == "max_tokens":
            how = CUT
        return parsed[0], how, answer
    k = v.get("key")
    if not isinstance(k, str):
        return None
    response = v.get("response")
    if not isinstance(response, dict):
        status = v.get("status")
        return (k, "errored", None) if isinstance(status, str) and status else None
    candidates = response.get("candidates")
    first = candidates[0] if isinstance(candidates, list) and candidates and isinstance(candidates[0], dict) else None
    if first is None:
        blocked = isinstance(response.get("promptFeedback"), dict) and response["promptFeedback"].get("blockReason")
        return k, ("refused" if blocked else "unreadable"), None
    if first.get("finishReason") in ("SAFETY", "PROHIBITED_CONTENT", "BLOCKLIST", "SPII", "RECITATION"):
        return k, "refused", None
    content = first.get("content")
    parts = content.get("parts") if isinstance(content, dict) else None
    texts = [p["text"] for p in parts if isinstance(p, dict) and isinstance(p.get("text"), str)
             and not p.get("thought")] if isinstance(parts, list) else []
    joined = "".join(texts)
    if first.get("finishReason") not in (None, "STOP") or not joined.strip():
        return k, "unreadable", None
    return k, "read", joined


def results(path, keys):
    """(counts, {key: (how, text)}) of a result file of either form: of the lines of one key the first that is read
    is the one counted, else the first; every other one is a duplicate. `results_unreadable`."""
    try:
        with open(path, "rb") as f:
            data = f.read()
    except OSError:
        raise L.Refuse("results_unreadable")
    counts = {w: 0 for w in COUNT_WORDS}
    chosen = {}
    for raw in data.split(b"\n"):
        if not raw.strip():
            continue
        try:
            parsed = result_of(raw.decode("utf-8"))
        except UnicodeDecodeError:
            parsed = None
        if parsed is None:
            counts["skipped"] += 1
        elif parsed[0] not in keys:
            counts["stale"] += 1
        elif parsed[0] not in chosen:
            chosen[parsed[0]] = parsed[1:]
        else:
            counts["duplicate"] += 1
            if parsed[1] == "read" and chosen[parsed[0]][0] != "read":
                chosen[parsed[0]] = parsed[1:]
    for how, _ in chosen.values():
        counts["unreadable" if how == CUT else how] += 1
    return counts, chosen


def verdict(text):
    """The judge's verdict {"points","failing_choice","reason"} of an answer text, or None."""
    t = text.strip()
    m = re.match(r"^```(?:json)?\s*\n(.*)\n```$", t, re.S)
    if m:
        t = m.group(1)
    try:
        v = json.loads(t)
    except ValueError:
        return None
    if not L.valid(v, JUDGE_SCHEMA) or not 0 <= v["points"] <= 10:
        return None
    return v


# The canonical answer line.
def answer_line(text):
    """{"construct","name","cite":[...],"engine"} of the first line of the answer that matches the form (enclosing
    backticks stripped), wherever it stands, or None when no line does. The prompt asks for the line first and last,
    so an answer cut at its token limit still carries it; a later line, even a different one, is not read."""
    for raw in (text or "").splitlines():
        m = ANSWER_LINE.match(raw.strip().strip("`").strip())
        if m:
            return {"construct": m.group(1), "name": m.group(2), "cite": m.group(3).split(","), "engine": m.group(4)}
    return None


# The corpus at its pinned commit.
class Corpus:
    """The files of the corpus at the commit `ci/corpus-pin.txt` names at the clone's commit."""

    def __init__(self, path, repo):
        pin = repo.text(PIN).strip()
        if not re.fullmatch(r"[0-9a-f]{40}", pin):
            raise L.Refuse("repo_unreadable")
        try:
            self.clone = E.Clone(path, pin)
        except L.Refuse:
            raise L.Refuse("corpus_unreadable")
        self.lines = {}

    def count(self, path):
        """The number of lines of the file at the pin, or None when it is not a file there."""
        if path not in self.lines:
            n = None
            if not L.is_academy(path) and ".." not in path.split("/"):
                out = self.clone.git(["cat-file", "--batch"], ("%s:%s\n" % (self.clone.commit, path)).encode())
                header, _, rest = (out or b"").partition(b"\n")
                fields = header.split(b" ")
                if len(fields) == 3 and fields[1] == b"blob" and fields[2].isdigit():
                    data = rest[:int(fields[2])]
                    n = data.count(b"\n") + (0 if not data or data.endswith(b"\n") else 1)
            self.lines[path] = n
        return self.lines[path]

    def resolves(self, cite):
        path, _, span = cite.rpartition(":")
        a, _, b = span.partition("-")
        n = self.count(path)
        return n is not None and 1 <= int(a) <= int(b) <= n


# The record.
def record(store, model, report, cost_micros):
    """One `record_eval_run` of the run; (outcome, parameters). `store_failed`, exit 3, on any refusal."""
    measured = report["measured_briefs"]
    params = {"suite": SUITE, "target_model": model, "effort": "batch", "passed": report["correct_briefs"],
              "failed": measured - report["correct_briefs"], "stopped": report["stopped"] + report["cut"],
              "score_bps": (10000 * report["correct_briefs"]) // measured if measured else 0,
              "cost_usd_micros": cost_micros}
    engine = L.Engine(store, CLIENT, role=ROLE)
    body = {"action_type": "record_eval_run", "parameters": params, "agent": AGENT,
            "request_id": PREFIX + L.sha256(L.canon(["record_eval_run", report["digest"], params]))[:40]}
    outcome, _ = engine.apply(body)
    if outcome not in ("applied", "already_applied"):
        raise L.Refuse("store_failed", exit_code=3)
    return outcome, params
