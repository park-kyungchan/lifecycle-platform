#!/usr/bin/env python3
"""The guard of the policy's model lists (specs/ap/policy.md R26, R27).

Usage:
  check-policy-model-lists.py --base <file> --head <file> [--request <key>]... [--eval-run <key>]...
  check-policy-model-lists.py --git [--base-commit <rev>]

The first form compares two policy files as `ap policy guard` does without the store: a change of an
owner list (models.allowed, models.never, routing.map, quota_routing.tiers, reviews.models, reviews.advice, reviews.rank, reviews.same_family_pairs, front_end) needs a
--request, a change of a qualification list (ontology.qualified, roles.<role>.models) a --request and
an --eval-run. The second form is the step of ./check: host/etc/agent-platform/policy.json at the base
commit against the file at HEAD, the citations taken from the messages of the commits from the base to
HEAD and from the lines the diff adds. Without a base commit nothing is compared.

Exit 0 with {"status":"ok",...} on stdout; 2 with {"error":{"code","field","detail"}} on stderr.
Reads only; writes nothing.
"""
import json
import os
import re
import subprocess
import sys

POLICY_SOURCE = "host/etc/agent-platform/policy.json"
OWNER_LISTS = ("models.allowed", "models.never", "routing.map", "quota_routing.tiers", "reviews.models", "reviews.advice", "reviews.rank", "reviews.same_family_pairs", "front_end")
KEY_RE = re.compile(r"act-[A-Za-z0-9._-]{1,116}")
SEP = "[ \\t\\r\\n:=`'\"]+"
REQUEST_CITE_RE = re.compile(r"(?<![A-Za-z0-9._-])act-rq-[A-Za-z0-9._-]*[A-Za-z0-9]")
EVAL_RUN_CITE_RE = re.compile(
    r"(?<![A-Za-z0-9_])eval_run(?:" + SEP + r"keys?)?" + SEP + r"(act-[A-Za-z0-9._-]*[A-Za-z0-9])"
)


class Refusal(Exception):
    def __init__(self, code, field, detail=None):
        super().__init__(code)
        self.code, self.field, self.detail = code, field, detail


def canonical(present, value):
    """The canonical JSON of a member (keys sorted, no space), None when absent."""
    if not present:
        return None
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=False)


def member_at(v, path):
    for k in path:
        if not isinstance(v, dict) or k not in v:
            return False, None
        v = v[k]
    return True, v


def changes(base, head):
    """The changed owner lists and qualification lists of two policies."""

    def differs(path):
        return canonical(*member_at(base, path)) != canonical(*member_at(head, path))

    owner = [p for p in OWNER_LISTS if differs(p.split("."))]
    qualification = []
    for key in ("ontology.qualified", "ontology.suite", "ontology.bar_bps", "ontology.evidence"):
        if differs(key.split(".")):
            qualification.append(key)
    names = set()
    for v in (base, head):
        roles = v.get("roles")
        if isinstance(roles, dict):
            names.update(roles)
    for name in sorted(names):
        if differs(["roles", name, "models"]):
            qualification.append(f"roles.{name}.models")
    return owner, qualification


def citations(text):
    """The owner requests and eval runs a text cites, each once, in the order of the text."""
    requests, eval_runs = [], []
    for m in REQUEST_CITE_RE.finditer(text):
        if m.group(0) not in requests:
            requests.append(m.group(0))
    for m in EVAL_RUN_CITE_RE.finditer(text):
        if m.group(1) not in eval_runs:
            eval_runs.append(m.group(1))
    return requests, eval_runs


def guard(base, head, requests, eval_runs):
    owner, qualification = changes(base, head)
    changed = owner + qualification
    if not changed:
        return {"status": "ok", "changed": [], "requests": [], "eval_runs": []}
    if not requests:
        raise Refusal("model_list_requires_owner_request", "request", {"changed": changed, "requests": requests})
    counted = []
    if qualification:
        if not eval_runs:
            raise Refusal(
                "qualification_requires_eval_run", "eval_run", {"changed": qualification, "eval_runs": eval_runs}
            )
        counted = list(eval_runs)
    return {"status": "ok", "changed": changed, "requests": list(requests), "eval_runs": counted}


def policy_object(text, field):
    try:
        v = json.loads(text)
    except ValueError:
        raise Refusal("policy_invalid", field, f"{field} is not JSON")
    if not isinstance(v, dict):
        raise Refusal("policy_invalid", field, f"{field} is not one JSON object")
    return v


def read_file(path, field):
    try:
        with open(path, encoding="utf-8") as f:
            text = f.read()
    except (OSError, UnicodeDecodeError):
        raise Refusal("policy_invalid", field, f"{field} is not a readable file")
    return policy_object(text, field)


def git(*words):
    p = subprocess.run(["git", "-c", "core.quotePath=false", *words], capture_output=True)
    if p.returncode != 0:
        return None
    return p.stdout.decode("utf-8", "surrogateescape")


def base_commit(given):
    """The base of the --git form, or None: the given one, the base of a pull request of GitHub Actions, else
    outside GitHub Actions the merge base of HEAD with refs/remotes/origin/main."""
    rev = given
    if rev is None and os.environ.get("GITHUB_ACTIONS") == "true":
        if os.environ.get("GITHUB_EVENT_NAME") not in ("pull_request", "pull_request_target"):
            return None
        try:
            with open(os.environ.get("GITHUB_EVENT_PATH", ""), encoding="utf-8") as f:
                rev = json.load(f)["pull_request"]["base"]["sha"]
        except (OSError, ValueError, KeyError, TypeError):
            return None
        if not isinstance(rev, str):
            return None
    if rev is None:
        main = git("rev-parse", "--verify", "--quiet", "refs/remotes/origin/main^{commit}")
        if main is None:
            return None
        rev = git("merge-base", main.strip(), "HEAD")
        if rev is None:
            return None
        rev = rev.strip()
    full = git("rev-parse", "--verify", "--quiet", f"{rev}^{{commit}}")
    return full.strip() if full else None


def policy_at(commit):
    listed = git("ls-tree", commit, "--", POLICY_SOURCE)
    if listed is None:
        raise Refusal("policy_invalid", "git", f"{commit} cannot be read")
    if not listed.strip():
        return {}
    text = git("show", f"{commit}:{POLICY_SOURCE}")
    if text is None:
        raise Refusal("policy_invalid", "git", f"{commit}:{POLICY_SOURCE} cannot be read")
    return policy_object(text, commit)


def git_form(given):
    base = base_commit(given)
    if base is None:
        if os.environ.get("GITHUB_ACTIONS") != "true":
            print("check-policy-model-lists: no base commit (refs/remotes/origin/main); model list comparison left out", file=sys.stderr)
        return {"status": "ok", "base": None, "changed": [], "requests": [], "eval_runs": []}
    before, after = policy_at(base), policy_at("HEAD")
    owner, qualification = changes(before, after)
    if not owner and not qualification:
        return {"status": "ok", "base": base, "changed": [], "requests": [], "eval_runs": []}
    messages = git("log", "--format=%B", f"{base}..HEAD") or ""
    diff = git("diff", "--no-color", "--no-ext-diff", base, "HEAD") or ""
    added = "\n".join(line[1:] for line in diff.splitlines() if line.startswith("+") and not line.startswith("+++"))
    requests, eval_runs = citations(messages + "\n" + added)
    answer = guard(before, after, requests, eval_runs)
    answer["base"] = base
    return answer


def parse(argv):
    if argv[:1] == ["--git"]:
        rest = argv[1:]
        if not rest:
            return "git", None
        if len(rest) == 2 and rest[0] in ("--base-commit", "--base-ref") and rest[1]:
            return "git", rest[1]
        raise Refusal("usage", "args")
    base = head = None
    requests, eval_runs = [], []
    i = 0
    while i < len(argv):
        if i + 1 >= len(argv):
            raise Refusal("usage", "args")
        word, value = argv[i], argv[i + 1]
        if word == "--base" and base is None:
            base = value
        elif word == "--head" and head is None:
            head = value
        elif word == "--request" and KEY_RE.fullmatch(value):
            requests.append(value)
        elif word == "--eval-run" and KEY_RE.fullmatch(value):
            eval_runs.append(value)
        else:
            raise Refusal("usage", "args")
        i += 2
    if base is None or head is None:
        raise Refusal("usage", "args")
    return "files", (base, head, requests, eval_runs)


def main(argv):
    try:
        form, args = parse(argv)
        if form == "git":
            answer = git_form(args)
        else:
            base, head, requests, eval_runs = args
            answer = guard(read_file(base, "base"), read_file(head, "head"), requests, eval_runs)
    except Refusal as r:
        print(json.dumps({"error": {"code": r.code, "field": r.field, "detail": r.detail}}), file=sys.stderr)
        return 2
    print(json.dumps(answer))
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
