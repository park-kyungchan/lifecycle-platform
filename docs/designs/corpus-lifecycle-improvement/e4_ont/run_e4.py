"""E4: can corpus lifecycle decisions run as Ontology actions on this host's engine (ont-sql)?
Creates a throwaway store directory, installs corpus_eval.schema.json there (file form, temporary store only),
and drives the E2E case through the normal entry points 'ont --sql-store DIR action apply|validate|batch',
'search', 'aggregate', 'fn', 'log'. Touches no installed store. Usage: python3 -I -B run_e4.py <scratch_dir> <out.json> [scale_n]
"""
import json, os, pathlib, subprocess, sys, time
here = pathlib.Path(__file__).resolve().parent
d = pathlib.Path(sys.argv[1]); out = sys.argv[2]; N = int(sys.argv[3]) if len(sys.argv) > 3 else 12000
d.mkdir(parents=True, exist_ok=False); os.chmod(d, 0o700)
NS = {"instance": "scratch", "account": "fable-eval"}
def ref(t, k): return {"object_type": t, "namespace": NS, "native_key": k}
def ont(args, body=None, env=None):
    e = dict(os.environ); e.pop("ONT_ROLE", None); e.pop("ONT_AGENT", None); e.update(env or {})
    t = time.time()
    p = subprocess.run(["ont", "--sql-store", str(d), *args], input=json.dumps(body) if body is not None else None, capture_output=True, text=True, env=e)
    ms = round((time.time() - t) * 1000)
    txt = p.stdout.strip() or p.stderr.strip()
    try: j = json.loads(txt.splitlines()[-1])
    except Exception: j = {"raw": txt[:400]}
    return p.returncode, j, ms
def brief(rc, j, ms):
    r = j.get("result") if isinstance(j.get("result"), dict) else {}
    o = {"exit": rc, "ms": ms, "status": j.get("status"), "outcome": r.get("outcome") or j.get("outcome"), "code": j.get("code")}
    for k in ("failed", "detail", "field", "hint"):
        if k in j: o[k] = j[k] if not isinstance(j[k], str) else j[k][:160]
    return {k: v for k, v in o.items() if v is not None}
steps = []
def act(label, action, params, role=None, rid=None, expected=None, agent="fable-eval"):
    body = {"action_type": action, "parameters": params, "agent": agent, "session": "e4"}
    if role: body["role"] = role
    if rid: body["request_id"] = rid
    if expected is not None: body["expected"] = expected
    rc, j, ms = ont(["action", "apply"], body); b = brief(rc, j, ms); b.update({"label": label, "action": action, "role": role}); steps.append(b); return j
res = {"ont_version": subprocess.run(["ont", "--version"], capture_output=True, text=True).stdout.strip(), "steps": steps}
rc, j, ms = ont(["schema", "install", str(here / "corpus_eval.schema.json")]); res["install"] = brief(rc, j, ms)
(d / "roles.json").write_text(json.dumps({"principals": {f"uid:{os.getuid()}": ["corpus_intake", "corpus_steward"]}})); os.chmod(d / "roles.json", 0o600)
item, r1, r2 = ref("source_item", "palantir-docs:foundry/ontology/overview"), ref("source_revision", "ontology-overview@aaaa1111"), ref("source_revision", "ontology-overview@bbbb2222")
# 1 intake admits; 2 denied actors
act("no role claimed: admit refused", "admit_item", {"source_item": item, "publisher": "palantir-docs", "source_class": "documentation", "canonical_url": "https://example.invalid/docs/old-url"})
act("intake admits the item", "admit_item", {"source_item": item, "publisher": "palantir-docs", "source_class": "documentation", "canonical_url": "https://example.invalid/docs/old-url"}, role="corpus_intake", rid="admit-item-1")
act("intake admits revision 1", "admit_revision", {"source_revision": r1, "item": item, "content_sha256": "aaaa1111", "path": "palantir/docs/foundry/ontology/overview.md", "corpus_commit": "c1"}, role="corpus_intake", rid="admit-r1")
act("DENIED: intake tries to publish", "publish_revision", {"source_revision": r1, "source_item": item}, role="corpus_intake", rid="pub-r1-by-intake")
act("DENIED: role the roles file does not admit", "withdraw_item", {"source_item": item, "reason": "x"}, role="retrieval_agent", rid="wd-by-retrieval")
act("steward publishes revision 1", "publish_revision", {"source_revision": r1, "source_item": item}, role="corpus_steward", rid="pub-r1")
act("RETRY same request_id, same parameters", "publish_revision", {"source_revision": r1, "source_item": item}, role="corpus_steward", rid="pub-r1")
act("RETRY same request_id, other parameters", "publish_revision", {"source_revision": r2, "source_item": item}, role="corpus_steward", rid="pub-r1")
act("RETRY as a new request (no request_id reuse): criteria stop the duplicate", "publish_revision", {"source_revision": r1, "source_item": item}, role="corpus_steward", rid="pub-r1-again")
# 3 the page changes URL and heading: a new revision, explicit supersession
act("intake admits revision 2 (new URL, new heading)", "admit_revision", {"source_revision": r2, "item": item, "content_sha256": "bbbb2222", "path": "palantir/docs/foundry/ontology/overview.md", "corpus_commit": "c2"}, role="corpus_intake", rid="admit-r2")
rc, v, ms = ont(["action", "validate"], {"action_type": "supersede_revision", "parameters": {"old": r1, "new": r2}, "role": "corpus_steward", "agent": "fable-eval", "session": "e4"})
basis = (v.get("result") or {}).get("basis") or v.get("basis")
res["validate_basis_shape"] = str(basis)[:300]
exp = None
if isinstance(basis, list): exp = [{"id": b["id"], "revision": b["revision"]} for b in basis if isinstance(b, dict) and "id" in b and "revision" in b]
act("steward supersedes r1 by r2", "supersede_revision", {"old": r1, "new": r2}, role="corpus_steward", rid="sup-1", expected=exp)
act("STALE WRITE: same supersede again with the old expected revisions", "supersede_revision", {"old": r1, "new": r2}, role="corpus_steward", rid="sup-2-stale", expected=exp)
rc, g, ms = ont(["get"], {"id": r1}); o = (g.get("result") or {}).get("object") or g.get("result") or {}
res["historical_revision_still_readable"] = {"exit": rc, "text": json.dumps(g)[:500]}
rc, f, ms = ont(["fn", "servable_revisions"], {"parameters": {}}); res["servable_after_supersede"] = {"exit": rc, "ms": ms, "answer": json.dumps(f.get("result", f))[:400]}
# 4 withdrawal and restore
act("steward withdraws the item", "withdraw_item", {"source_item": item, "reason": "publisher removed the page"}, role="corpus_steward", rid="wd-1")
rc, f, ms = ont(["fn", "servable_revisions"], {"parameters": {}}); res["servable_after_withdraw"] = {"exit": rc, "answer": json.dumps(f.get("result", f))[:300]}
act("REFUSED BY CRITERION: revision admitted for a withdrawn item", "admit_revision", {"source_revision": ref("source_revision", "ontology-overview@cccc3333"), "item": item, "content_sha256": "cccc3333", "path": "p", "corpus_commit": "c3"}, role="corpus_intake", rid="admit-r3")
act("steward restores the item", "restore_item", {"source_item": item}, role="corpus_steward", rid="rs-1")
rc, f, ms = ont(["fn", "servable_revisions"], {"parameters": {}}); res["servable_after_restore"] = {"exit": rc, "answer": json.dumps(f.get("result", f))[:300]}
# 5 releases
rel1, rel2 = ref("search_release", "rel-1"), ref("search_release", "rel-2")
act("intake proposes release 1 without a score", "propose_release", {"search_release": rel1, "manifest_digest": "m1", "corpus_commit": "c2", "recipe": "chunk-v1/prefix-v1/gemini-embedding-001-768"}, role="corpus_intake", rid="rel1")
act("REFUSED BY CRITERION: publish an unscored release", "publish_release", {"search_release": rel1}, role="corpus_steward", rid="pubrel1")
act("intake proposes release 2 with a score", "propose_release", {"search_release": rel2, "manifest_digest": "m2", "corpus_commit": "c2", "recipe": "chunk-v1/prefix-v1/gemini-embedding-001-768", "eval_hit_at_5": 16}, role="corpus_intake", rid="rel2")
act("steward publishes release 2", "publish_release", {"search_release": rel2}, role="corpus_steward", rid="pubrel2")
# 6 reads by role
rc, s0, ms = ont(["search"], {"object_type": "source_item", "limit": 5}); res["read_no_role"] = {"exit": rc, "n": len((s0.get("result") or {}).get("objects", [])), "code": s0.get("code")}
rc, s1, ms = ont(["search"], {"object_type": "source_item", "limit": 5}, env={"ONT_ROLE": "retrieval_agent"}); res["read_role_retrieval_agent(no read grant, not in roles file)"] = {"exit": rc, "n": len((s1.get("result") or {}).get("objects", [])), "code": s1.get("code"), "detail": s1.get("detail")}
rc, lg, ms = ont(["log"], {"object": item, "limit": 20}); rows = (lg.get("result") or {}).get("rows") or (lg.get("result") or {}).get("actions") or []
res["audit_log_for_item"] = {"exit": rc, "rows": len(rows), "first": json.dumps(rows[:1])[:600] if rows else json.dumps(lg)[:400]}
rc, lr, ms = ont(["log"], {"outcome": "refused", "limit": 20}); rr = (lr.get("result") or {}).get("rows") or []
res["refusals_logged"] = {"exit": rc, "rows": len(rr), "codes": sorted({str(x.get("code")) for x in rr})}
# 7 scale: N revisions (a fifth of today's chunk count) as Ontology-owned objects
t0 = time.time(); ok = 0; first_fail = None
for b in range(0, N, 64):
    acts = [{"action_type": "admit_revision", "request_id": f"i{i}", "parameters": {"source_revision": ref("source_revision", f"bulk@{i:06d}"), "item": item, "content_sha256": f"{i:064d}", "path": f"palantir/docs/bulk/{i:06d}.md", "corpus_commit": "c9"}} for i in range(b, min(b + 64, N))]
    rc, j, ms = ont(["action", "batch"], {"request_id": f"bulk-{b}", "role": "corpus_intake", "agent": "fable-eval", "session": "e4", "actions": acts})
    if rc == 0: ok += len(acts)
    elif first_fail is None: first_fail = {"at": b, "text": json.dumps(j)[:400]}
load_s = time.time() - t0
sz = sum(p.stat().st_size for p in d.glob("corpus_eval.sqlite*"))
sc = {"objects_requested": N, "objects_applied": ok, "first_failure": first_fail, "load_seconds": round(load_s, 1), "ms_per_object": round(load_s * 1000 / max(ok, 1), 2), "store_bytes": sz, "bytes_per_object": round(sz / max(ok, 1))}
rc, j, ms = ont(["search"], {"object_type": "source_revision", "where": {"eq": ["status", "published"]}, "limit": 10}); r = j.get("result") or {}
sc["search_eq_status_published"] = {"exit": rc, "ms": ms, "objects": len(r.get("objects", [])), "basis": r.get("basis"), "continuation": bool(r.get("continuation")), "code": j.get("code")}
rc, j, ms = ont(["search"], {"object_type": "source_revision", "where": {"eq": ["content_sha256", f"{N-1:064d}"]}, "limit": 10}); r = j.get("result") or {}
sc["search_eq_last_sha"] = {"exit": rc, "ms": ms, "objects": len(r.get("objects", [])), "basis": r.get("basis"), "continuation": bool(r.get("continuation")), "code": j.get("code")}
rc, j, ms = ont(["aggregate"], {"object_type": "source_revision", "group_by": ["status"], "metrics": ["count"]}); sc["aggregate_by_status"] = {"exit": rc, "ms": ms, "text": json.dumps(j.get("result", j))[:500]}
rc, j, ms = ont(["around"], {"from": {"object_type": "source_item"}, "path": ["revisions"], "limit": 10}); r = j.get("result") or {}
sc["around_item_revisions"] = {"exit": rc, "ms": ms, "objects": len(r.get("objects", [])), "basis": json.dumps(r.get("basis"))[:300], "code": j.get("code"), "text": json.dumps(j)[:300] if rc else None}
rc, j, ms = ont(["fn", "servable_revisions"], {"parameters": {}}); sc["fn_servable"] = {"exit": rc, "ms": ms, "code": j.get("code"), "n": len((j.get("result") or {}).get("answer", [])) if isinstance((j.get("result") or {}).get("answer"), list) else None}
act("withdraw with %d revisions linked" % ok, "withdraw_item", {"source_item": item, "reason": "scale probe"}, role="corpus_steward", rid="wd-scale")
res["scale"] = sc
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n"); print(json.dumps(res, indent=1))
