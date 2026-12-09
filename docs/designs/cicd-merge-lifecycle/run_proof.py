#!/usr/bin/env python3
"""Proof of the candidate work@34 on the engine, synthetic data only. Builds a scratch store from nothing, installs v33 then
plans and installs v34 there, and applies the cases with the roles that would apply them. Usage: run_proof.py (in proof/)."""
import json, os, shutil, subprocess, sys, hashlib, concurrent.futures as cf
D = os.path.dirname(os.path.abspath(__file__)); S = os.path.join(D, 'store')
NS = {"instance": "vps://palantirkc", "account": "root"}
def ref(t, k): return {"object_type": t, "namespace": NS, "native_key": k}
def ont(args, body=None, now=None, role=None):
    cmd = ['ont', '--sql-store', S] + (['--now', str(now)] if now else []) + args
    env = {**os.environ, 'ONT_ROLE': role} if role else None
    r = subprocess.run(cmd, input=json.dumps(body) if body is not None else None, capture_output=True, text=True, env=env)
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
    a = ont(['search'], {"object_type": i['object_type'], "limit": 1000}, role='lead')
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
json.dump({"principals": {"uid:0": ["lead", "measure", "deliver", "dispatch", "train", "watch"]}}, open(os.path.join(S, 'roles.json'), 'w'))
r = subprocess.run(['ont', '--sql-store', S, 'schema', 'install', os.path.join(D, 'v33.json')], capture_output=True, text=True); print('install v33:', (json.loads(r.stdout or r.stderr).get('status')))
p = ont(['schema', 'plan', os.path.join(D, 'v34.json')])
print('plan v33 -> v34: breaking', p.get('breaking'), 'uncovered', len(p.get('uncovered') or []), 'changes', len(p.get('changes') or []), 'plan_sha256', (p.get('plan_sha256') or '')[:8])
open(os.path.join(D, 'plan-v34.md'), 'w').write(subprocess.run(['ont', '--sql-store', S, 'schema', 'plan', os.path.join(D, 'v34.json'), '--markdown'], capture_output=True, text=True).stdout)
r = subprocess.run(['ont', '--sql-store', S, 'schema', 'install', os.path.join(D, 'v34.json')], capture_output=True, text=True); print('install v34:', (json.loads(r.stdout or r.stderr).get('status')))

# seeds (synthetic): a request, an intent, accepting packet reviews, each of its own pull request and head
REPO = 'synthetic/repo'; TR = ref('trunk', REPO + ':main'); tip0 = c40('tip0')
a = apply('lead', 'record_request', {"words": "synthetic: proof of the merge train", "words_verified": True, "reading": "synthetic", "kind": "order", "topic": "proof-cml", "said_at": "2026-12-09T08:00:00Z", "record": "/synthetic/session.jsonl#1"}, T0, False)
RQ = created(a, 'request')
INT = ref('intent', 'proof-cml')
apply('lead', 'draft_intent', {"intent": INT, "outcome": "synthetic", "first_user": "synthetic", "origin": RQ}, T0, False)
apply('lead', 'assume_intent', {"intent": INT, "reason": "synthetic proof"}, T0, False)
k = [0]
def review(repo, pr, head, t, family='anthropic', author_family='google'):
    k[0] += 1
    fam = {k2: v for k2, v in (('family', family), ('author_family', author_family)) if v}
    a = apply('lead', 'start_unit_review', {"kind": "packet", "repository": repo, "pull_request": pr, "head": head, "model": "synthetic", "effort": "high", "prompt": "/synthetic/prompt-%d.md" % k[0], "prompt_sha256": sha('p%d' % k[0]), "intent": INT, **fam}, t, False)
    rv = created(a, 'review')
    b = apply('lead', 'close_unit_review', {"review": rv, "verdict": "accept", "report": "/synthetic/report-%d.md" % k[0], "report_sha256": sha('r%d' % k[0]), "account": "synthetic", "session": "synthetic-reviewer"}, t + 1, False)
    if b.get('status') == 'refused': print('    seed review refused', json.dumps(b)[:300])
    return rv
hA, hB, hC, hD = c40('headA'), c40('headB'), c40('headC'), c40('headD')
rA, rB, rC, rD = review(REPO, 1, hA, T0 + 10), review(REPO, 2, hB, T0 + 20), review(REPO, 3, hC, T0 + 30), review(REPO, 4, hD, T0 + 40)
rS = review(REPO, 5, c40('headS'), T0 + 50, family='google', author_family='google')
rN = review(REPO, 6, c40('headN'), T0 + 55, family='anthropic', author_family=None)
REV = {}
def req(pr, head, rv, t, by='lead-session', role='lead', trunk=None, repo=REPO, show=True, **kw):
    a = apply(role, 'request_merge', {"trunk": trunk or TR, "repository": repo, "pull_request": pr, "head": head, "review": rv, "head_branch": "synthetic/branch-%d" % pr, "requested_by": by, **kw}, t, show)
    if a.get('status') != 'refused': REV[created(a, 'merge')['native_key']] = rv
    return a
def cand(m, base): return c40('cand' + m['native_key'] + base)
def start(m, base, t, role='train', mode='machine_merge', guarded=False, files=0, rid=None, show=True, trunk=None):
    return apply(role, 'start_merge', {"merge": m, "trunk": trunk or TR, "review": REV[m['native_key']], "mode": mode, "base": base, "candidate": cand(m, base), "candidate_tree": c40('tree' + m['native_key'] + base),
                                       "overlap_files": files, "overlap_guarded": guarded, "relevels": 0, "queued_seconds": 60}, t, show, rid)
def permit(m, rv, t, role='train', **kw):
    return apply(role, 'permit_landing', {"merge": m, "trunk": TR, "review": rv, **kw}, t)
def close(m, outcome, t, commit=None, role='train'):
    p = {"merge": m, "trunk": TR, "outcome": outcome, "landing_seconds": 420}
    if commit: p.update(merged_commit=commit, check_conclusion='success', check_seconds=400)
    return apply(role, 'close_merge', p, t)

print('\nM1 the trunk, the queue and the refusals of a request (roles lead, dispatch)\n')
req(1, hA, rA, T0 + 100)                                  # no trunk yet
apply('lead', 'declare_trunk', {"trunk": TR, "repository": REPO, "branch": "main", "tip": tip0}, T0 + 110)
apply('lead', 'declare_trunk', {"trunk": TR, "repository": REPO, "branch": "main", "tip": c40('zero')}, T0 + 111)   # a second declare
mA = created(req(1, hA, rA, T0 + 120), 'merge')
req(1, hA, rA, T0 + 121)                                  # the same pull request again
req(2, hB, rA, T0 + 122)                                  # a review of another head and pull request
req(9, hB, rB, T0 + 123)                                  # the review of pull request 2 for pull request 9
req(5, c40('headS'), rS, T0 + 124)                        # reviewed by the author's family
req(6, c40('headN'), rN, T0 + 124)                        # the author's family is not recorded
req(2, hB, rB, T0 + 125, role='dispatch', by='stage', approved_by='spoofed', approval_reason='none')   # a stage approves its own overlap
mB = created(req(2, hB, rB, T0 + 130, role='dispatch', by='stage'), 'merge')
mC = created(req(3, hC, rC, T0 + 140), 'merge')
print('    fn sql_merge_queue:', json.dumps([(r['pull_request'], r['status']) for r in fn('sql_merge_queue', {})]))

print('\nM2 one merge holds the trunk; the order of the requests; only the train starts; the stale base of pull request 544 as a refusal\n')
start(mB, tip0, T0 + 200)                                 # not the oldest
start(mA, tip0, T0 + 201, role='lead')                    # the Lead is granted every action; the criterion refuses it
start(mA, c40('stale'), T0 + 202)                         # a candidate built on another tip
start(mA, tip0, T0 + 203)
print('    trunk.active_merge is merge A:', (get(TR).get('active_merge') or {}).get('native_key') == mA['native_key'])
start(mB, tip0, T0 + 204)                                 # the trunk is taken
apply('train', 'sync_trunk', {"trunk": TR, "tip": c40('outside')}, T0 + 205)
cA = cand(mA, tip0)
close(mA, 'landed', T0 + 206, cA)                         # landed without permit_landing
close(mA, 'withdrawn', T0 + 207)                          # not an outcome of a close
permit(mA, rB, T0 + 208)                                  # another merge's review
permit(mA, rA, T0 + 209)
close(mA, 'landed', T0 + 210)                             # landed without its commit and its check
close(mA, 'landed', T0 + 211, c40('not-the-candidate'))   # a machine merge closed landed as another commit
apply('train', 'close_merge', {"merge": mA, "trunk": TR, "outcome": "landed", "merged_commit": cA, "check_conclusion": "failure", "landing_seconds": 1}, T0 + 212)   # landed with a failed check
close(mA, 'landed', T0 + 620, cA)
req(1, hA, rA, T0 + 625)                                  # the same head of the same pull request again, after it landed
print('    trunk.tip is the merged commit, active_merge cleared:', get(TR).get('tip') == cA, get(TR).get('active_merge') is None)
start(mB, tip0, T0 + 630)                                 # built before A landed: the write skew, refused
start(mB, cA, T0 + 640)
close(mB, 'check_failed', T0 + 1000)
print('    trunk.tip unchanged after a failed check:', get(TR).get('tip') == cA, '; merge B:', {k: get(mB).get(k) for k in ('status', 'outcome')})

print('\nM3 an overlap on a guarded path waits for the Lead and does not block the queue\n')
start(mC, cA, T0 + 1010, guarded=True, files=2)
apply('train', 'refuse_merge', {"merge": mC, "outcome": "landed"}, T0 + 1011)
apply('train', 'refuse_merge', {"merge": mC, "outcome": "needs_approval", "overlap_files": 2, "overlap_guarded": True}, T0 + 1012)
req(3, hC, rC, T0 + 1099, approved_by='lead-session')     # an approval without its reason
mC2 = created(req(3, hC, rC, T0 + 1100, approved_by='lead-session', approval_reason='synthetic: read the two files; the edits do not meet'), 'merge')
start(mC2, cA, T0 + 1110, guarded=True, files=2)

print('\nM4 between the start and the landing: a revoked review, a hold; the trunk is freed, nothing lands\n')
apply('lead', 'revoke_review', {"review": rC, "reason": "synthetic: revoked while the check ran"}, T0 + 1200)
permit(mC2, rC, T0 + 1210)
close(mC2, 'review_missing', T0 + 1220)
mD = created(req(4, hD, rD, T0 + 1300), 'merge')
start(mD, cA, T0 + 1310)
apply('lead', 'set_hold', {"subject": TR, "effect": "merges on synthetic/repo:main", "until": "synthetic condition"}, T0 + 1320)
permit(mD, rD, T0 + 1330)
close(mD, 'held', T0 + 1340)
req(4, hD, rD, T0 + 1350)                                 # a request under the hold
apply('lead', 'set_hold', {"subject": INT, "effect": "work of proof-cml", "until": "synthetic condition"}, T0 + 1360)
print('    trunk free and tip unchanged:', get(TR).get('active_merge') is None, get(TR).get('tip') == cA)

print('\nM5 a second trunk: a hold on the intent, a withdrawal, a sync after a merge outside the train\n')
TR2 = ref('trunk', 'synthetic/other:main'); apply('lead', 'declare_trunk', {"trunk": TR2, "repository": 'synthetic/other', "branch": "main", "tip": tip0}, T0 + 1700)
r9 = review('synthetic/other', 9, hB, T0 + 1701)
req(9, hB, r9, T0 + 1705, trunk=TR2, repo='synthetic/other', intent=INT)      # the intent is held
m9 = created(req(9, hB, r9, T0 + 1710, role='dispatch', by='stage', trunk=TR2, repo='synthetic/other'), 'merge')
apply('dispatch', 'withdraw_merge', {"merge": m9, "requested_by": "another-stage"}, T0 + 1719)   # not the requester
apply('dispatch', 'withdraw_merge', {"merge": m9, "requested_by": "stage"}, T0 + 1720)
apply('train', 'sync_trunk', {"trunk": TR2, "tip": c40('outside')}, T0 + 1730)
print('    trunk 2 tip is the synced commit:', get(TR2).get('tip') == c40('outside'))

print('\nM6 two trains at once: exactly one start is applied\n')
TR3 = ref('trunk', 'synthetic/race:main'); apply('lead', 'declare_trunk', {"trunk": TR3, "repository": 'synthetic/race', "branch": "main", "tip": tip0}, T0 + 1800, False)
ms = []
for i in range(2):
    rr = review('synthetic/race', 20 + i, c40('race%d' % i), T0 + 1801 + i * 5)
    ms.append(created(req(20 + i, c40('race%d' % i), rr, T0 + 1810, trunk=TR3, repo='synthetic/race', show=False), 'merge'))
def race(i): return start(ms[i], tip0, T0 + 1820, rid='race-%d' % i, show=False, trunk=TR3)
with cf.ThreadPoolExecutor(2) as ex: res = list(ex.map(race, range(2)))
outs = sorted(((a.get('result') or {}).get('outcome') or a.get('status')) + ('' if a.get('status') != 'refused' else ' ' + str(a.get('code')) + ' ' + json.dumps(a.get('failed') or '')) for a in res)
print('    two start_merge of two merges queued in the same second, applied at once:', outs)

print('\nM7 checks of the hosting service as check_run on the host github (role measure); a run and its job; a superseded head\n')
apply('lead', 'declare_host', {"host": ref('host', 'github'), "node": "github-actions", "machine": "github"}, T0 + 1900)
def run(cmd, head, kind, secs, ext, event='pull_request'):
    return apply('measure', 'record_check_run', {"host": ref('host', 'github'), "command": cmd, "exit_code": 0, "duration_seconds": secs, "started_at": "2026-12-09T12:31:00Z", "ended_at": "2026-12-09T12:38:00Z",
        "repository": REPO, "head": head, "event": event, "external_id": ext, "conclusion": "success", "queued_seconds": 2, "pull_request": 1, "run_kind": kind}, T0 + 1910)
run('rust', hA, 'run', 430, 'run-1'); run('rust/test', hA, 'job', 416, 'run-1/job-test'); run('rust', c40('olderHeadOfA'), 'run', 425, 'run-0')
apply('measure', 'record_check_run', {"command": "./check", "exit_code": 0, "duration_seconds": 456, "started_at": "2026-12-09T12:31:00Z", "ended_at": "2026-12-09T12:38:36Z"}, T0 + 1911)

print('\nM7b a landed merge is marked installed, with and without an install object (role deliver)\n')
apply('deliver', 'mark_merge_installed', {"merge": mB, "install_seconds": 120}, T0 + 1950)     # merge B did not land
apply('deliver', 'mark_merge_installed', {"merge": mA, "install_seconds": 120}, T0 + 1951)     # a repository ap deliver only checks out: no install object
apply('deliver', 'mark_merge_installed', {"merge": mA, "install_seconds": 130}, T0 + 1952)     # twice
print('    fn sql_waste checks_by_host (a run of the hosting service once, its job not added):', json.dumps([r for r in fn('sql_waste', {"since": "2026-12-09T00:00:00Z", "until": "2026-12-10T00:00:00Z"}) if r['measure'] == 'checks_by_host']))

print('\nM8 the flow as functions\n')
W = {"since": "2026-12-09T00:00:00Z", "until": "2026-12-10T00:00:00Z"}
print('    fn sql_merge_queue:', json.dumps(fn('sql_merge_queue', {})))
print('    fn sql_merge_flow:', json.dumps(fn('sql_merge_flow', W)))
print('    fn sql_merge_flow (repository synthetic/other):', json.dumps(fn('sql_merge_flow', {**W, "repository": "synthetic/other"})))
print('    fn sql_ci_flow:', json.dumps(fn('sql_ci_flow', W)))
print('    fn sql_merge_flow (role dispatch):', json.dumps(fn('sql_merge_flow', W, 'dispatch')))

print('\nM9 write sets of open units of two intents that meet\n')
apply('lead', 'record_request', {"words": "synthetic: second intent", "words_verified": True, "reading": "synthetic", "kind": "order", "topic": "proof-cml", "said_at": "2026-12-09T08:01:00Z", "record": "/synthetic/session.jsonl#2"}, T0 + 2000, False)
print('    fn sql_write_set_overlap (no open unit):', json.dumps(fn('sql_write_set_overlap', {})))
print('    fn sql_write_set_overlap (role watch, the default role of the brief):', json.dumps(fn('sql_write_set_overlap', {}, role='watch')))
print('    fn sql_merge_queue (role watch): rows', len(fn('sql_merge_queue', {}, role='watch')) if isinstance(fn('sql_merge_queue', {}, role='watch'), list) else fn('sql_merge_queue', {}, role='watch'))
print('    fn sql_merge_flow (role watch):', json.dumps(fn('sql_merge_flow', {"since": "2026-12-09T00:00:00Z", "until": "2026-12-10T00:00:00Z"}, role='watch')))
