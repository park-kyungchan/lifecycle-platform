#!/usr/bin/env bash
# Scratch-store rehearsal for the corpus Ontology domain (ontology/corpus.schema.json).
# Usage: bash ontology/corpus/rehearsal.sh /path/to/ont
set -euo pipefail
[[ $# == 1 ]] || { echo 'usage: rehearsal.sh /path/to/ont' >&2; exit 1; }
unset ONT_ROLE ONT_AGENT
export ONT=$(realpath -- "$1")
repo_root=$(cd -- "$(dirname -- "$(realpath "$0")")/../.." && pwd -P)
rehearsal_root=$(mktemp -d)
trap 'rm -rf -- "$rehearsal_root"' EXIT

python3 -I -B - "$ONT" "$repo_root" "$rehearsal_root" <<'PY'
import json
import os
import stat
import subprocess
import sys
from pathlib import Path

ONT = sys.argv[1]
REPO = Path(sys.argv[2])
ROOT = Path(sys.argv[3])
SCHEMA_SRC = REPO / "ontology" / "corpus.schema.json"
ROLES_SRC = REPO / "ontology" / "corpus" / "roles.json"
INSTALL_SH = REPO / "ontology" / "corpus" / "install.sh"
BASE_ENV = {k: v for k, v in os.environ.items() if k not in ("ONT_AGENT", "ONT_ROLE")}
BASE_ENV["ONT"] = ONT
NOW = 1796500000


def tick(step=10):
    global NOW
    NOW += step
    return NOW


def run_ont(store, args, body=None, now=None, role_env=None):
    cmd = [ONT, "--sql-store", str(store)] + (["--now", str(now)] if now is not None else []) + list(args)
    env = dict(BASE_ENV)
    if role_env is not None:
        env["ONT_ROLE"] = role_env
    p = subprocess.run(cmd, input="" if body is None else json.dumps(body), text=True, capture_output=True, env=env, timeout=60)
    try:
        data = json.loads(p.stdout)
    except ValueError as err:
        raise AssertionError(f"ont {args} rc={p.returncode} out={p.stdout!r} err={p.stderr!r}") from err
    return p.returncode, data


def ok(store, args, body=None, now=None, role_env=None):
    rc, data = run_ont(store, args, body=body, now=now, role_env=role_env)
    assert rc == 0 and data.get("status") == "ok", f"expected ok {args}: rc={rc} data={data}"
    return data


def refused(store, args, code, body=None, now=None, role_env=None, failed=None, detail=None):
    rc, data = run_ont(store, args, body=body, now=now, role_env=role_env)
    assert rc == 2 and data.get("status") == "refused", f"expected refused {code} {args}: rc={rc} data={data}"
    got = data.get("code") or (data.get("result") or {}).get("code")
    assert got == code, f"expected code {code}, got {got} in {data}"
    if failed is not None:
        got_failed = data.get("failed") or (data.get("result") or {}).get("failed") or []
        assert failed in got_failed, f"expected failed {failed}, got {got_failed} in {data}"
    if detail is not None:
        got_detail = data.get("detail") or (data.get("result") or {}).get("detail")
        assert got_detail == detail, f"expected detail {detail}, got {got_detail} in {data}"
    return data


def apply(store, action, rid, params, role, expect="applied"):
    body = {
        "action_type": action,
        "request_id": rid,
        "agent": "rehearsal",
        "session": "corpus-rehearsal",
        "role": role,
        "parameters": params,
    }
    res = ok(store, ["action", "apply", "--client", "rehearsal"], body=body, now=tick())["result"]
    assert res["outcome"] == expect, f"{action}/{rid}: {res}"
    return res


def call_fn(store, name, params=None, role_env=None):
    rc, data = run_ont(store, ["fn", name], body={"parameters": params or {}}, role_env=role_env)
    assert rc == 0 and data.get("function") == name, f"expected fn {name}: rc={rc} data={data}"
    return data["answer"]


def seed_roles(store):
    roles = sorted(json.loads(ROLES_SRC.read_text(encoding="utf-8"))["principals"]["uid:0"])
    principals = {"uid:0": roles}
    if os.geteuid() != 0:
        principals[f"uid:{os.geteuid()}"] = roles
    p = store / "roles.json"
    p.write_text(json.dumps({"principals": principals}) + "\n", encoding="utf-8")
    p.chmod(0o600)


schema = json.loads(SCHEMA_SRC.read_text(encoding="utf-8"))
NS = schema["namespace"]
oid = lambda kind, key: {"object_type": kind, "namespace": NS, "native_key": key}

# Verify schema check and empty-store schema plan on the real schema file.
chk = subprocess.run([ONT, "schema", "check", str(SCHEMA_SRC)], text=True, capture_output=True, env=BASE_ENV, timeout=60)
assert chk.returncode == 0 and json.loads(chk.stdout).get("clean") is True, (chk.returncode, chk.stdout, chk.stderr)

# Prepare scratch store with a copy of the schema whose globs point to synthetic fixture JSONL files.
fixtures_dir = ROOT / "fixtures"
fixtures_dir.mkdir(mode=0o700)
pal_items = fixtures_dir / "palantir-items.jsonl"
ant_items = fixtures_dir / "anthropic-items.jsonl"
pal_rows = [
    {
        "item": "https://palantir.example/docs/ontology-system",
        "area": "palantir",
        "class": "documentation",
        "path": "palantir/docs/foundry/architecture-center/ontology-system.md",
        "source": "https://palantir.example/docs/ontology-system",
        "title": "The Ontology system",
        "sha256": "a" * 64,
        "aliases": ["https://palantir.example/old/ontology-system"],
        "publisher_state": "listed",
        "duplicate_of": None,
        "time": 1796000000,
    },
    {
        "item": "https://palantir.example/writing/mirror-post",
        "area": "palantir",
        "class": "writing",
        "path": "palantir/writing/blog/mirror-post.md",
        "source": "https://palantir.example/writing/mirror-post",
        "title": "Mirror post",
        "sha256": "b" * 64,
        "aliases": [],
        "publisher_state": None,
        "duplicate_of": "https://palantir.example/docs/ontology-system",
        "time": 1796000000,
    },
]
ant_rows = [
    {
        "item": "path:anthropic/writing/notes/local-only.md",
        "area": "anthropic",
        "class": "writing",
        "path": "anthropic/writing/notes/local-only.md",
        "source": None,
        "title": None,
        "sha256": "c" * 64,
        "aliases": [],
        "publisher_state": None,
        "duplicate_of": None,
        "time": 0,
    },
]
pal_items.write_text("".join(json.dumps(r) + "\n" for r in pal_rows), encoding="utf-8")
ant_items.write_text("".join(json.dumps(r) + "\n" for r in ant_rows), encoding="utf-8")

schema_copy = json.loads(SCHEMA_SRC.read_text(encoding="utf-8"))
schema_copy["sources"]["publications"]["glob"] = [str(pal_items), str(ant_items)]
schema_copy_path = ROOT / "corpus.fixture.schema.json"
schema_copy_path.write_text(json.dumps(schema_copy, indent=2) + "\n", encoding="utf-8")

store = ROOT / "store"
store.mkdir(mode=0o700)
seed_roles(store)
inst = ok(store, ["schema", "install", str(schema_copy_path)])
assert inst["result"]["domain"] == "corpus" and inst["result"]["version"] == 2, inst

# Case 1: roles (no role, the other role, an unlisted role) via ont scenario (design invariant 8).
all_actions = list(schema["action_types"].keys())
assert len(all_actions) == 7, all_actions
intake_actions = ["propose_release", "record_citation"]
steward_actions = ["publish_release", "rollback_release", "record_release_eval", "withdraw_publication", "restore_publication"]

sc_none = ok(store, ["scenario"], body={
    "domain": "corpus",
    "steps": [{"action_type": a, "parameters": {}} for a in all_actions] + [{"fn": "withdrawn_items"}, {"fn": "served_releases"}],
})
assert [s["refusal"]["code"] for s in sc_none["steps"][:7]] == ["not_granted"] * 7, sc_none
assert sc_none["steps"][7]["answer"] == [] and sc_none["steps"][8]["answer"] == 0, sc_none

sc_intake = ok(store, ["scenario"], body={
    "domain": "corpus",
    "role": "corpus_intake",
    "steps": [{"action_type": a, "parameters": {}} for a in steward_actions],
})
assert [s["refusal"]["code"] for s in sc_intake["steps"]] == ["not_granted"] * 5, sc_intake

sc_steward = ok(store, ["scenario"], body={
    "domain": "corpus",
    "role": "corpus_steward",
    "steps": [{"action_type": a, "parameters": {}} for a in intake_actions],
})
assert [s["refusal"]["code"] for s in sc_steward["steps"]] == ["not_granted"] * 2, sc_steward

sc_unlisted = ok(store, ["scenario"], body={
    "domain": "corpus",
    "role": "unlisted_actor",
    "steps": [{"action_type": "propose_release", "parameters": {}}],
})
assert sc_unlisted["steps"][0]["refusal"]["code"] == "role_not_admitted", sc_unlisted
assert sc_unlisted["steps"][0]["refusal"]["detail"] == "role_not_listed", sc_unlisted

# Also verify roleless reads work on all four types and corpus_intake can record a citation.
for otype in ("publication", "publication_ruling", "search_release", "citation"):
    res = ok(store, ["search"], body={"object_type": otype, "limit": 5})
    assert res["result"]["objects"] == [], (otype, res)

cite_id = oid("citation", "docs/designs/sample.md:10-20")
apply(store, "record_citation", "cite-1", {
    "citation": cite_id,
    "pinned": "palantir/docs/foundry/architecture-center/ontology-system.md:13-25@aaaaaaaaaaaa",
    "quote_sha256": "d" * 64,
    "citing_file": "docs/designs/sample.md",
    "citing_commit": "e" * 40,
    "last_verdict": "exact",
}, role="corpus_intake")
print("case roles: ok")

# Case 2: log (a refused apply recorded in ont log).
rel_probe = oid("search_release", "rel-probe")
refused(store, ["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(), body={
    "action_type": "publish_release",
    "request_id": "denied-intake-pub",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_intake",
    "parameters": {"search_release": rel_probe},
})
refused(store, ["action", "apply", "--client", "rehearsal"], "role_not_admitted", now=tick(), detail="role_not_listed", body={
    "action_type": "propose_release",
    "request_id": "denied-unlisted",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "nobody",
    "parameters": {},
})
refused(store, ["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(), body={
    "action_type": "propose_release",
    "request_id": "denied-roleless",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "parameters": {},
})
log_res = ok(store, ["log"], body={"outcome": "refused", "limit": 20})["result"]["rows"]
refused_pairs = {(r["action_type"], r["code"], r["actor"].get("role")) for r in log_res}
assert ("publish_release", "not_granted", "corpus_intake") in refused_pairs, log_res
assert ("propose_release", "role_not_admitted", "nobody") in refused_pairs, log_res
assert ("propose_release", "not_granted", None) in refused_pairs, log_res
print("case log: ok")

# Case 3: index (fixture lines through a schema copy with their globs, twice).
idx1 = ok(store, ["index"], now=tick())["result"]["sources"]
assert len(idx1) == 1 and idx1[0]["source"] == "publications", idx1
assert idx1[0]["records"] == 3 and idx1[0]["appended"]["initial"] == 3, idx1
idx2 = ok(store, ["index"], now=tick())["result"]["sources"]
assert idx2[0]["records"] == 3 and idx2[0]["unchanged"] == 3 and idx2[0]["appended"] == {"initial": 0, "update": 0, "refresh": 0, "retraction": 0}, idx2

pub1 = oid("publication", "https://palantir.example/docs/ontology-system")
pub2 = oid("publication", "https://palantir.example/writing/mirror-post")
got_pub2 = ok(store, ["get"], body={"id": pub2})["result"]["objects"][0]["observations"][-1]["fields"]
assert got_pub2["duplicate_of"]["value"] == pub1, got_pub2
assert got_pub2["publisher_state"]["kind"] == "missing", got_pub2
print("case index: ok")

# Case 4: gate (no parent, equal, lower score, more defects).
rel_base = oid("search_release", "rel-base")
rel_eq = oid("search_release", "rel-eq")
rel_low_doc = oid("search_release", "rel-low-doc")
rel_low_write = oid("search_release", "rel-low-write")
rel_more_defects = oid("search_release", "rel-more-defects")

# Missing parent refused by propose_release.
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="parent_missing", body={
    "action_type": "propose_release",
    "request_id": "prop-missing-parent",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_intake",
    "parameters": {
        "search_release": oid("search_release", "rel-orphan"),
        "manifest_digest": "1" * 64,
        "corpus_commit": "2" * 40,
        "recipe": "v1",
        "parent": oid("search_release", "rel-absent"),
    },
})

apply(store, "propose_release", "prop-base", {
    "search_release": rel_base,
    "manifest_digest": "1" * 64,
    "corpus_commit": "2" * 40,
    "recipe": "chunk-v1/bm25",
    "sealed_documentation": 800,
    "sealed_writing": 750,
    "authority_defects": 1,
    "eval_digest": "3" * 64,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_base}) is True

apply(store, "propose_release", "prop-eq", {
    "search_release": rel_eq,
    "manifest_digest": "4" * 64,
    "corpus_commit": "5" * 40,
    "recipe": "chunk-v1/bm25",
    "parent": rel_base,
    "sealed_documentation": 800,
    "sealed_writing": 750,
    "sealed_transcript": 500,
    "authority_defects": 1,
    "eval_digest": "6" * 64,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_eq}) is True

apply(store, "propose_release", "prop-low-doc", {
    "search_release": rel_low_doc,
    "manifest_digest": "7" * 64,
    "corpus_commit": "5" * 40,
    "recipe": "chunk-v1/bm25",
    "parent": rel_base,
    "sealed_documentation": 799,
    "sealed_writing": 750,
    "authority_defects": 1,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_low_doc}) is False

apply(store, "propose_release", "prop-low-write", {
    "search_release": rel_low_write,
    "manifest_digest": "8" * 64,
    "corpus_commit": "5" * 40,
    "recipe": "chunk-v1/bm25",
    "parent": rel_base,
    "sealed_documentation": 800,
    "sealed_writing": 749,
    "authority_defects": 1,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_low_write}) is False

apply(store, "propose_release", "prop-more-defects", {
    "search_release": rel_more_defects,
    "manifest_digest": "9" * 64,
    "corpus_commit": "5" * 40,
    "recipe": "chunk-v1/bm25",
    "parent": rel_base,
    "sealed_documentation": 800,
    "sealed_writing": 750,
    "authority_defects": 2,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_more_defects}) is False

refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="release_gate_failed", body={
    "action_type": "publish_release",
    "request_id": "pub-low-doc",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_low_doc},
})
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="release_gate_failed", body={
    "action_type": "publish_release",
    "request_id": "pub-more-defects",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_more_defects},
})
print("case gate: ok")

# Case 5: publish (first, replace, a second unreplaced refused, rollback).
assert call_fn(store, "served_releases", {}) == 0
apply(store, "publish_release", "pub-base", {"search_release": rel_base}, role="corpus_steward")
assert call_fn(store, "served_releases", {}) == 1
assert call_fn(store, "served_releases", {"except": rel_base}) == 0

# Re-publishing an already published release fails not_candidate.
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="not_candidate", body={
    "action_type": "publish_release",
    "request_id": "pub-base-again",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_base},
})

# Publishing a second release without replaces is refused not_the_served_release.
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="not_the_served_release", body={
    "action_type": "publish_release",
    "request_id": "pub-eq-no-replace",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_eq},
})

# Publishing rel_eq replacing rel_base succeeds and leaves rel_base status published.
apply(store, "publish_release", "pub-eq", {"search_release": rel_eq, "replaces": rel_base}, role="corpus_steward")
base_fields = ok(store, ["get"], body={"id": rel_base})["result"]["objects"][0]["observations"][-1]["fields"]
assert base_fields["status"]["value"] == "published", base_fields
assert call_fn(store, "served_releases", {}) == 1
assert call_fn(store, "served_releases", {"except": rel_eq}) == 0
assert call_fn(store, "served_releases", {"except": rel_base}) == 1

# Rollback rel_eq restores rel_base as the sole served release.
apply(store, "rollback_release", "rb-eq", {"search_release": rel_eq, "reason": "canary regression"}, role="corpus_steward")
eq_fields = ok(store, ["get"], body={"id": rel_eq})["result"]["objects"][0]["observations"][-1]["fields"]
assert eq_fields["status"]["value"] == "rolled_back" and eq_fields["rollback_reason"]["value"] == "canary regression", eq_fields
assert call_fn(store, "served_releases", {}) == 1
assert call_fn(store, "served_releases", {"except": rel_base}) == 0

# Rolling back an already rolled_back release is refused not_published.
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="not_published", body={
    "action_type": "rollback_release",
    "request_id": "rb-eq-again",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_eq, "reason": "duplicate"},
})
print("case publish: ok")

# Case 5b: record_release_eval (one-time baseline bootstrap on sole served release, via ont scenario and live applies).
eval_scores = {
    "sealed_documentation": 810,
    "sealed_writing": 760,
    "sealed_transcript": 520,
    "authority_defects": 1,
    "eval_digest": "a" * 64,
}
sc_eval_steward = ok(store, ["scenario"], body={
    "domain": "corpus",
    "role": "corpus_steward",
    "steps": [
        {"action_type": "record_release_eval", "parameters": {"search_release": rel_low_doc, **eval_scores}},
        {"action_type": "record_release_eval", "parameters": {"search_release": rel_eq, **eval_scores}},
        {"action_type": "record_release_eval", "parameters": {"search_release": rel_base, **eval_scores}},
    ],
})
assert sc_eval_steward["steps"][0]["refusal"]["code"] == "submission_criteria" and "not_the_served_release" in sc_eval_steward["steps"][0]["refusal"]["failed"], sc_eval_steward
assert sc_eval_steward["steps"][1]["refusal"]["code"] == "submission_criteria" and "not_the_served_release" in sc_eval_steward["steps"][1]["refusal"]["failed"], sc_eval_steward
assert sc_eval_steward["steps"][2]["refusal"]["code"] == "submission_criteria" and "eval_already_recorded" in sc_eval_steward["steps"][2]["refusal"]["failed"], sc_eval_steward

# Live scratch applies: publish two unscored releases so rel_boot1 is replaced published and rel_boot2 is sole served.
rel_boot1 = oid("search_release", "rel-boot-1")
rel_boot2 = oid("search_release", "rel-boot-2")
apply(store, "propose_release", "prop-boot1", {
    "search_release": rel_boot1,
    "manifest_digest": "b" * 64,
    "corpus_commit": "c" * 40,
    "recipe": "chunk-v1/bm25",
}, role="corpus_intake")
apply(store, "publish_release", "pub-boot1", {"search_release": rel_boot1, "replaces": rel_base}, role="corpus_steward")
apply(store, "propose_release", "prop-boot2", {
    "search_release": rel_boot2,
    "manifest_digest": "d" * 64,
    "corpus_commit": "e" * 40,
    "recipe": "chunk-v1/bm25",
}, role="corpus_intake")
apply(store, "publish_release", "pub-boot2", {"search_release": rel_boot2, "replaces": rel_boot1}, role="corpus_steward")

# Scenario check against unscored sole served release (rel_boot2) and replaced published release (rel_boot1).
sc_eval_boot = ok(store, ["scenario"], body={
    "domain": "corpus",
    "role": "corpus_steward",
    "steps": [
        {"action_type": "record_release_eval", "parameters": {"search_release": rel_boot1, **eval_scores}},
        {"action_type": "record_release_eval", "parameters": {"search_release": rel_boot2, **eval_scores}},
        {"action_type": "record_release_eval", "parameters": {"search_release": rel_boot2, **eval_scores}},
    ],
})
assert sc_eval_boot["steps"][0]["refusal"]["code"] == "submission_criteria" and "not_the_served_release" in sc_eval_boot["steps"][0]["refusal"]["failed"], sc_eval_boot
assert sc_eval_boot["steps"][1]["outcome"] == "applied", sc_eval_boot
assert sc_eval_boot["steps"][2]["refusal"]["code"] == "submission_criteria" and "eval_already_recorded" in sc_eval_boot["steps"][2]["refusal"]["failed"], sc_eval_boot

# Roleless and corpus_intake refused not_granted on live apply.
refused(store, ["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(), body={
    "action_type": "record_release_eval",
    "request_id": "eval-roleless",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "parameters": {"search_release": rel_boot2, **eval_scores},
})
refused(store, ["action", "apply", "--client", "rehearsal"], "not_granted", now=tick(), body={
    "action_type": "record_release_eval",
    "request_id": "eval-intake",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_intake",
    "parameters": {"search_release": rel_boot2, **eval_scores},
})

# candidate, rolled_back, and replaced published releases refused not_the_served_release on live apply.
for rid, target in (
    ("eval-candidate", rel_low_doc),
    ("eval-rolled-back", rel_eq),
    ("eval-replaced", rel_boot1),
):
    refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="not_the_served_release", body={
        "action_type": "record_release_eval",
        "request_id": rid,
        "agent": "rehearsal",
        "session": "corpus-rehearsal",
        "role": "corpus_steward",
        "parameters": {"search_release": target, **eval_scores},
    })

# Sole served published release with no eval succeeds once.
apply(store, "record_release_eval", "eval-boot2-once", {"search_release": rel_boot2, **eval_scores}, role="corpus_steward")
boot2_fields = ok(store, ["get"], body={"id": rel_boot2})["result"]["objects"][0]["observations"][-1]["fields"]
assert boot2_fields["sealed_documentation"]["value"] == 810, boot2_fields
assert boot2_fields["sealed_writing"]["value"] == 760, boot2_fields
assert boot2_fields["sealed_transcript"]["value"] == 520, boot2_fields
assert boot2_fields["authority_defects"]["value"] == 1, boot2_fields
assert boot2_fields["eval_digest"]["value"] == "a" * 64, boot2_fields

# Second call on rel_boot2 refused eval_already_recorded.
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="eval_already_recorded", body={
    "action_type": "record_release_eval",
    "request_id": "eval-boot2-twice",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_boot2, **eval_scores},
})

# Child candidates gated against bootstrapped rel_boot2: lower score or higher defects refused, equal/higher publishes.
rel_child_low = oid("search_release", "rel-boot2-child-low")
rel_child_defects = oid("search_release", "rel-boot2-child-defects")
rel_child_pass = oid("search_release", "rel-boot2-child-pass")

apply(store, "propose_release", "prop-boot2-low", {
    "search_release": rel_child_low,
    "manifest_digest": "f" * 64,
    "corpus_commit": "1" * 40,
    "recipe": "chunk-v2/bm25",
    "parent": rel_boot2,
    "sealed_documentation": 809,
    "sealed_writing": 760,
    "sealed_transcript": 520,
    "authority_defects": 1,
    "eval_digest": "2" * 64,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_child_low}) is False
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="release_gate_failed", body={
    "action_type": "publish_release",
    "request_id": "pub-boot2-low",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_child_low, "replaces": rel_boot2},
})

apply(store, "propose_release", "prop-boot2-defects", {
    "search_release": rel_child_defects,
    "manifest_digest": "3" * 64,
    "corpus_commit": "1" * 40,
    "recipe": "chunk-v2/bm25",
    "parent": rel_boot2,
    "sealed_documentation": 810,
    "sealed_writing": 760,
    "sealed_transcript": 520,
    "authority_defects": 2,
    "eval_digest": "4" * 64,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_child_defects}) is False
refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="release_gate_failed", body={
    "action_type": "publish_release",
    "request_id": "pub-boot2-defects",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"search_release": rel_child_defects, "replaces": rel_boot2},
})

apply(store, "propose_release", "prop-boot2-pass", {
    "search_release": rel_child_pass,
    "manifest_digest": "5" * 64,
    "corpus_commit": "1" * 40,
    "recipe": "chunk-v2/bm25",
    "parent": rel_boot2,
    "sealed_documentation": 820,
    "sealed_writing": 760,
    "sealed_transcript": 525,
    "authority_defects": 1,
    "eval_digest": "6" * 64,
}, role="corpus_intake")
assert call_fn(store, "release_gate", {"candidate": rel_child_pass}) is True
apply(store, "publish_release", "pub-boot2-pass", {"search_release": rel_child_pass, "replaces": rel_boot2}, role="corpus_steward")
assert call_fn(store, "served_releases", {}) == 1
assert call_fn(store, "served_releases", {"except": rel_child_pass}) == 0
print("case record_release_eval: ok")

# Case 6: withdraw (twice refused, withdrawn_items, restore).
assert call_fn(store, "withdrawn_items", {}) == []

refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="publication_missing", body={
    "action_type": "withdraw_publication",
    "request_id": "wd-missing",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"publication": oid("publication", "https://absent.example/page"), "reason": "not indexed"},
})

wd_res = apply(store, "withdraw_publication", "wd-1", {"publication": pub2, "reason": "duplicate mirror pair"}, role="corpus_steward")
ruling_id = next(e["id"] for e in wd_res["edits"] if e["id"]["object_type"] == "publication_ruling" and e["change"] == "initial")

refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="ruling_already_open", body={
    "action_type": "withdraw_publication",
    "request_id": "wd-2",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"publication": pub2, "reason": "duplicate again"},
})

wd_list = call_fn(store, "withdrawn_items", {})
assert wd_list == [{
    "item": "https://palantir.example/writing/mirror-post",
    "path": "palantir/writing/blog/mirror-post.md",
    "ruling": ruling_id["native_key"],
    "reason": "duplicate mirror pair",
}], wd_list

apply(store, "restore_publication", "rs-1", {"publication_ruling": ruling_id, "reason": "mirror resolved"}, role="corpus_steward")
assert call_fn(store, "withdrawn_items", {}) == []

refused(store, ["action", "apply", "--client", "rehearsal"], "submission_criteria", now=tick(), failed="ruling_not_open", body={
    "action_type": "restore_publication",
    "request_id": "rs-2",
    "agent": "rehearsal",
    "session": "corpus-rehearsal",
    "role": "corpus_steward",
    "parameters": {"publication_ruling": ruling_id, "reason": "already closed"},
})
print("case withdraw: ok")

# Case 7: install (a wrong digest: exit 2, nothing written; plan writes nothing; good digest installs 0700 dir + 0600 roles.json).
inst_target = ROOT / "install-target"
inst_env = dict(BASE_ENV, CORPUS_STORE=str(inst_target))

p_plan = subprocess.run(["bash", str(INSTALL_SH), "--plan"], text=True, capture_output=True, env=inst_env, timeout=60)
assert p_plan.returncode == 0, (p_plan.returncode, p_plan.stdout, p_plan.stderr)
plan_json = json.loads(p_plan.stdout)
assert plan_json["status"] == "ok" and plan_json["domain"] == "corpus" and plan_json["from"] is None, plan_json
assert not inst_target.exists(), "install.sh --plan wrote to CORPUS_STORE"
good_digest = plan_json["plan_sha256"]

bad_digest = ("1" if good_digest[0] == "0" else "0") + good_digest[1:]
p_bad = subprocess.run(
    ["bash", str(INSTALL_SH), "--file", "--accepted-by", "req-rehearsal", "--plan-sha256", bad_digest],
    text=True, capture_output=True, env=inst_env, timeout=60,
)
assert p_bad.returncode == 2, (p_bad.returncode, p_bad.stdout, p_bad.stderr)
assert not inst_target.exists(), "install.sh with wrong digest created CORPUS_STORE"

# --file against the default store path must also exit 2 before any touch.
default_env = dict(BASE_ENV, CORPUS_STORE="/var/lib/ontology-platform/ont/corpus")
p_def = subprocess.run(
    ["bash", str(INSTALL_SH), "--file", "--accepted-by", "req-rehearsal", "--plan-sha256", good_digest],
    text=True, capture_output=True, env=default_env, timeout=60,
)
assert p_def.returncode == 2, (p_def.returncode, p_def.stdout, p_def.stderr)

p_ok = subprocess.run(
    ["bash", str(INSTALL_SH), "--file", "--accepted-by", "req-rehearsal", "--plan-sha256", good_digest],
    text=True, capture_output=True, env=inst_env, timeout=60,
)
assert p_ok.returncode == 0, (p_ok.returncode, p_ok.stdout, p_ok.stderr)
assert stat.S_IMODE(inst_target.stat().st_mode) == 0o700, oct(inst_target.stat().st_mode)
assert stat.S_IMODE((inst_target / "roles.json").stat().st_mode) == 0o600, oct((inst_target / "roles.json").stat().st_mode)
assert (inst_target / "corpus.sqlite").is_file()

p_plan_after = subprocess.run(["bash", str(INSTALL_SH), "--plan"], text=True, capture_output=True, env=inst_env, timeout=60)
assert p_plan_after.returncode == 0, (p_plan_after.returncode, p_plan_after.stdout, p_plan_after.stderr)
plan_after = json.loads(p_plan_after.stdout)
assert plan_after["status"] == "ok" and plan_after["from"]["version"] == 2 and plan_after["changes"] == [], plan_after
print("case install: ok")

# Verify a failing rehearsal removes its scratch store before exiting 1.
cleanup_tmp = ROOT / "cleanup-check"
cleanup_tmp.mkdir(mode=0o700)
p_fail = subprocess.run(
    ["bash", str(REPO / "ontology" / "corpus" / "rehearsal.sh"), "/bin/false"],
    text=True, capture_output=True, env=dict(BASE_ENV, TMPDIR=str(cleanup_tmp)), timeout=60,
)
assert p_fail.returncode == 1, (p_fail.returncode, p_fail.stdout, p_fail.stderr)
assert list(cleanup_tmp.iterdir()) == [], f"rehearsal leaked scratch dir: {list(cleanup_tmp.iterdir())}"
PY
