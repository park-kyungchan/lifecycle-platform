#!/usr/bin/env python3
"""Proof of the candidate work@34 on the engine, synthetic data only. Builds a scratch store from nothing, installs v33 then
plans and installs v34 there, and applies the cases with the roles that would apply them. Usage: run_proof.py (in proof/)."""
import json, os, shutil, subprocess, sys, hashlib, concurrent.futures as cf
D = os.path.dirname(os.path.abspath(__file__)); S = os.path.join(D, 'store')
NS = {"instance": "vps://palantirkc", "account": "root"}
def ref(t, k): return {"object_type": t, "namespace": NS, "native_key": k}
def ont(args, body=None, now=None):
    cmd = ['ont', '--sql-store', S] + (['--now', str(now)] if now else []) + args
    r = subprocess.run(cmd, input=json.dumps(body) if body is not None else None, capture_output=True, text=True)
    out = r.stdout.strip() or r.stderr.strip()
    try: return json.loads(out)
    except Exception: return {'raw': out[:400], 'exit': r.returncode}
T0 = 1796817600  # 2026-12-09T12:00:00Z
n = [0]
def apply(role, action, params, now, show=True, rid=None):
    n[0] += 1
    a = ont(['action', 'apply'], {"action_type": action, "parameters": params, "role": role, "agent": "proof", "session": "proof", "request_id": rid or f"p{n[0]}"}, now)
    if a.get('status') == 'refused':
        codes = a.get('failed')
        line = f"{action} ({role}): REFUSED {a.get('code')} {json.dumps(codes) if codes else (a.get('field') or '')}".rstrip()
    else:
        line = f"{action} ({role}): {(a.get('result') or {}).get('outcome') or a.get('status')}"
    if show: print('    ' + line)
    return a
def created(a, t):
    r = a.get('result') or a
    for e in (r.get('edits') or []):
        i = e.get('id') or e.get('object') or {}
        if i.get('object_type') == t: return i
    return ref(t, r.get('action_id'))
def get(i):
    a = ont(['search'], {"object_type": i['object_type'], "limit": 1000})
    for o in (a.get('result') or {}).get('objects') or []:
        if o['id']['native_key'] == i['native_key']:
            return {k: v.get('value') for k, v in o['head']['fields'].items() if v.get('kind') == 'value'}
    return {}
def fn(name, params, role='lead'):
    r = subprocess.run(['ont', '--sql-store', S, 'fn', name], input=json.dumps({"parameters": params, "domain": "work"}), capture_output=True, text=True, env={**os.environ, 'ONT_ROLE': role})
    try:
        j = json.loads(r.stdout or r.stderr)
        return j.get('answer') if j.get('status') != 'refused' else 'REFUSED ' + str(j.get('code'))
    except Exception: return (r.stdout or r.stderr)[:300]
def sha(x): return hashlib.sha256(x.encode()).hexdigest()
def c40(x): return hashlib.sha1(x.encode()).hexdigest()

shutil.rmtree(S, ignore_errors=True); os.makedirs(S, mode=0o700)
json.dump({"principals": {"uid:0": ["lead", "measure", "deliver", "dispatch", "train"]}}, open(os.path.join(S, 'roles.json'), 'w'))
r = subprocess.run(['ont', '--sql-store', S, 'schema', 'install', os.path.join(D, 'v33.json')], capture_output=True, text=True); print('install v33:', (json.loads(r.stdout or r.stderr).get('status')))
p = ont(['schema', 'plan', os.path.join(D, 'v34.json')])
print('plan v33 -> v34: breaking', p.get('breaking'), 'uncovered', len(p.get('uncovered') or []), 'changes', len(p.get('changes') or []), 'plan_sha256', (p.get('plan_sha256') or '')[:8])
open(os.path.join(D, 'plan-v34.md'), 'w').write(subprocess.run(['ont', '--sql-store', S, 'schema', 'plan', os.path.join(D, 'v34.json'), '--markdown'], capture_output=True, text=True).stdout)
r = subprocess.run(['ont', '--sql-store', S, 'schema', 'install', os.path.join(D, 'v34.json')], capture_output=True, text=True); print('install v34:', (json.loads(r.stdout or r.stderr).get('status')))

# seeds (synthetic): a request, an intent, three accepting packet reviews of three heads, one of another head
REPO = 'synthetic/repo'; TR = ref('trunk', REPO + ':main'); tip0 = c40('tip0')
a = apply('lead', 'record_request', {"words": "synthetic: proof of the merge train", "words_verified": True, "reading": "synthetic", "kind": "order", "topic": "proof-cml", "said_at": "2026-12-09T08:00:00Z", "record": "/synthetic/session.jsonl#1"}, T0, False)
RQ = created(a, 'request')
a = apply('lead', 'draft_intent', {"intent": ref('intent', 'proof-cml'), "outcome": "synthetic", "first_user": "synthetic", "origin": RQ}, T0, False)
a = apply('lead', 'assume_intent', {"intent": ref('intent', 'proof-cml'), "reason": "synthetic proof"}, T0, False)
def review(head, t):
    a = apply('lead', 'start_unit_review', {"kind": "packet", "repository": REPO, "pull_request": 1, "head": head, "model": "synthetic", "effort": "high", "prompt": "/synthetic/prompt.md", "prompt_sha256": sha('p' + head), "intent": ref('intent', 'proof-cml')}, t, False)
    rv = created(a, 'review')
    b = apply('lead', 'close_unit_review', {"review": rv, "verdict": "accept", "report": "/synthetic/report.md", "report_sha256": sha('r' + head), "account": "synthetic", "session": "synthetic-reviewer"}, t + 1, False)
    if b.get('status') == 'refused': print('    seed review refused', json.dumps(b)[:300])
    return rv
hA, hB, hC = c40('headA'), c40('headB'), c40('headC'); rA, rB, rC = review(hA, T0 + 10), review(hB, T0 + 20), review(hC, T0 + 30)
def req(pr, head, rv, t, by='lead', role='lead', **kw):
    return apply(role, 'request_merge', {"trunk": TR, "repository": REPO, "pull_request": pr, "head": head, "review": rv, "requested_by": by, **kw}, t)
def start(m, base, t, role='train', mode='machine_merge', guarded=False, files=0, rid=None, show=True):
    return apply(role, 'start_merge', {"merge": m, "trunk": TR, "mode": mode, "base": base, "candidate_tree": c40('tree' + m['native_key'] + base), "overlap_files": files, "overlap_guarded": guarded, "queued_seconds": 60}, t, show, rid)
def close(m, outcome, t, commit=None, role='train'):
    p = {"merge": m, "trunk": TR, "outcome": outcome, "landing_seconds": 420}
    if commit: p.update(merged_commit=commit, check_conclusion='success', check_seconds=400)
    return apply(role, 'close_merge', p, t)

print('\nM1 the trunk, the queue and its refusals (roles lead and train)\n')
apply('lead', 'request_merge', {"trunk": TR, "repository": REPO, "pull_request": 1, "head": hA, "review": rA, "requested_by": "lead"}, T0 + 100)
apply('lead', 'declare_trunk', {"trunk": TR, "repository": REPO, "branch": "main", "tip": tip0}, T0 + 110)
mA = created(req(1, hA, rA, T0 + 120), 'merge')
req(1, hA, rA, T0 + 121)                       # the same pull request again
req(2, hB, rA, T0 + 122)                       # a review of another head
mB = created(req(2, hB, rB, T0 + 130), 'merge')
mC = created(req(3, hC, rC, T0 + 140), 'merge')
print('    fn sql_merge_queue:', json.dumps(fn('sql_merge_queue', {})))

print('\nM2 one merge holds the trunk; the order of the requests; only the train starts (the stale-base merge of pull request 544 as a refusal)\n')
start(mB, tip0, T0 + 200)                      # not the oldest
start(mA, tip0, T0 + 201, role='lead')         # not the train
start(mA, c40('stale'), T0 + 202)              # a candidate built on another tip
start(mA, tip0, T0 + 203)
start(mB, tip0, T0 + 204)                      # the trunk is taken
apply('train', 'sync_trunk', {"trunk": TR, "tip": c40('outside')}, T0 + 205)
close(mA, 'landed', T0 + 206)                  # landed without its commit
cA = c40('mergeA'); close(mA, 'landed', T0 + 620, cA)
print('    trunk.tip is the merged commit:', get(TR).get('tip') == cA)
start(mB, tip0, T0 + 630)                      # built before A landed: the write skew, refused
start(mB, cA, T0 + 640)
close(mB, 'check_failed', T0 + 1000)
print('    trunk.tip unchanged after a failed check:', get(TR).get('tip') == cA, '; merge B:', {k: get(mB).get(k) for k in ('status', 'outcome')})

print('\nM3 an overlap on a guarded path waits for a Lead and does not block the queue\n')
start(mC, cA, T0 + 1010, guarded=True, files=2)
apply('train', 'refuse_merge', {"merge": mC, "outcome": "landed"}, T0 + 1011)
apply('train', 'refuse_merge', {"merge": mC, "outcome": "needs_approval"}, T0 + 1012)
mC2 = created(req(3, hC, rC, T0 + 1100, approved_by='lead-session'), 'merge')
start(mC2, cA, T0 + 1110, guarded=True, files=2)
cC = c40('mergeC'); close(mC2, 'landed', T0 + 1500, cC)

print('\nM4 a hold on the trunk (the setting "Do not merge"), a withdrawal, a sync after a merge outside the train\n')
h = apply('lead', 'set_hold', {"subject": TR, "effect": "merges on synthetic/repo:main", "until": "synthetic condition"}, T0 + 1600)
mB2 = req(2, hB, rB, T0 + 1610)
print('    (hold kept; a second trunk shows the rest)')
TR2 = ref('trunk', 'synthetic/other:main'); apply('lead', 'declare_trunk', {"trunk": TR2, "repository": 'synthetic/other', "branch": "main", "tip": tip0}, T0 + 1700)
a = apply('lead', 'start_unit_review', {"kind": "packet", "repository": 'synthetic/other', "pull_request": 9, "head": hB, "model": "synthetic", "effort": "high", "prompt": "/synthetic/prompt2.md", "prompt_sha256": sha('p2'), "intent": ref('intent', 'proof-cml')}, T0 + 1701, False)
r9 = created(a, 'review'); apply('lead', 'close_unit_review', {"review": r9, "verdict": "accept", "report": "/synthetic/report2.md", "report_sha256": sha('r2'), "account": "synthetic", "session": "synthetic-reviewer"}, T0 + 1702, False)
m9 = created(apply('dispatch', 'request_merge', {"trunk": TR2, "repository": 'synthetic/other', "pull_request": 9, "head": hB, "review": r9, "requested_by": "stage"}, T0 + 1710), 'merge')
apply('dispatch', 'withdraw_merge', {"merge": m9}, T0 + 1720)
apply('train', 'sync_trunk', {"trunk": TR2, "tip": c40('outside')}, T0 + 1730)
print('    trunk 2 tip is the synced commit:', get(TR2).get('tip') == c40('outside'))

print('\nM5 two trains at once: exactly one start is applied\n')
TR3 = ref('trunk', 'synthetic/race:main'); apply('lead', 'declare_trunk', {"trunk": TR3, "repository": 'synthetic/race', "branch": "main", "tip": tip0}, T0 + 1800, False)
ms = []
for i in range(2):
    a = apply('lead', 'start_unit_review', {"kind": "packet", "repository": 'synthetic/race', "pull_request": 20 + i, "head": c40('race%d' % i), "model": "synthetic", "effort": "high", "prompt": "/synthetic/prompt-r%d.md" % i, "prompt_sha256": sha('pr%d' % i), "intent": ref('intent', 'proof-cml')}, T0 + 1801 + i * 5, False)
    rr = created(a, 'review'); apply('lead', 'close_unit_review', {"review": rr, "verdict": "accept", "report": "/synthetic/report-r.md", "report_sha256": sha('rr%d' % i), "account": "synthetic", "session": "synthetic-reviewer"}, T0 + 1802 + i * 5, False)
    ms.append(created(apply('lead', 'request_merge', {"trunk": TR3, "repository": 'synthetic/race', "pull_request": 20 + i, "head": c40('race%d' % i), "review": rr, "requested_by": "lead"}, T0 + 1810, False), 'merge'))
def race(i):
    return apply('train', 'start_merge', {"merge": ms[i], "trunk": TR3, "mode": "machine_merge", "base": tip0, "candidate_tree": c40('t%d' % i), "overlap_files": 0, "overlap_guarded": False, "queued_seconds": 1}, T0 + 1820, False, 'race-%d' % i)
with cf.ThreadPoolExecutor(2) as ex: res = list(ex.map(race, range(2)))
outs = sorted(((a.get('result') or {}).get('outcome') or a.get('status')) + ('' if a.get('status') != 'refused' else ' ' + str(a.get('code')) + ' ' + json.dumps(a.get('failed') or '')) for a in res)
print('    two start_merge of two merges queued in the same second, applied at once:', outs)

print('\nM7 a check of the hosting service as a check_run on the host github (role measure)\n')
apply('lead', 'declare_host', {"host": ref('host', 'github'), "node": "github-actions", "machine": "github"}, T0 + 1900)
apply('measure', 'record_check_run', {"host": ref('host', 'github'), "command": "rust/test", "exit_code": 0, "duration_seconds": 416, "started_at": "2026-12-09T12:31:00Z", "ended_at": "2026-12-09T12:37:56Z", "repository": REPO, "head": hA, "event": "pull_request", "external_id": "run-1/job-test", "conclusion": "success", "queued_seconds": 2, "superseded": True}, T0 + 1910)
apply('measure', 'record_check_run', {"command": "./check", "exit_code": 0, "duration_seconds": 456, "started_at": "2026-12-09T12:31:00Z", "ended_at": "2026-12-09T12:38:36Z"}, T0 + 1911)

print('\nM6 the flow as a function (role lead)\n')
print('    fn sql_merge_queue:', json.dumps(fn('sql_merge_queue', {})))
print('    fn sql_merge_flow:', json.dumps(fn('sql_merge_flow', {"since": "2026-12-09T00:00:00Z", "until": "2026-12-10T00:00:00Z"})))
print('    fn sql_merge_flow (role dispatch):', json.dumps(fn('sql_merge_flow', {"since": "2026-12-09T00:00:00Z", "until": "2026-12-10T00:00:00Z"}, 'dispatch'))[:160])
