#!/usr/bin/env python3
"""Read-only W0/W1 measurement of merge and CI/CD (intent cicd-merge-lifecycle).
usage: measure.py SINCE UNTIL [--live]   (UTC, YYYY-MM-DDTHH:MM:SSZ)
Sources: Git first-parent merges, gh PR + Actions run lists (baseline files, or --live gh api),
checks.jsonl, ap-deliver journal, agent run records. Prints one JSON object."""
import json, sys, subprocess, glob, os, re, statistics as S, datetime as D
from collections import Counter, defaultdict
SINCE, UNTIL = sys.argv[1], sys.argv[2]; LIVE = '--live' in sys.argv
BASE = '/root/workspace/work/ws-cicd-merge-lifecycle/baseline-20261209'
REPOS = {'lifecycle-platform': '/root/workspace/platforms/lifecycle-platform',
         'academy-platform': '/root/workspace/platforms/academy-platform',
         'lifecycle-corpus': '/root/workspace/external/reference-docs'}
def t(s):
    if not s: return None
    try: return D.datetime.fromisoformat(s.replace('Z', '+00:00')).astimezone(D.timezone.utc)
    except Exception: return None
A, Bn = t(SINCE), t(UNTIL)
def inw(x): return x is not None and A <= x < Bn
def sh(*a, cwd=None): return subprocess.run(a, cwd=cwd, capture_output=True, text=True).stdout
def mins(a, b): return None if (a is None or b is None) else round((b - a).total_seconds() / 60, 1)
def q(xs, p):
    xs = sorted(x for x in xs if x is not None)
    if not xs: return None
    return round(xs[min(len(xs) - 1, int(p * len(xs)))], 1)
def dist(xs):
    xs = [x for x in xs if x is not None]
    return {'n': len(xs), 'p50': q(xs, .5), 'p90': q(xs, .9), 'max': q(xs, 1), 'sum': round(sum(xs), 1)}
RELEVEL = re.compile(r"^Merge (origin/main|remote-tracking branch 'origin/main'|branch 'main')")
out = {'window': [SINCE, UNTIL], 'hours': round((Bn - A).total_seconds() / 3600, 1), 'repos': {}}
def gh_json(args):
    r = sh('gh', *args); 
    try: return json.loads(r)
    except Exception: return None
for repo, path in REPOS.items():
    full = 'park-kyungchan/' + repo
    if LIVE:
        prs = gh_json(['pr', 'list', '-R', full, '--state', 'all', '--limit', '300', '--search', 'updated:>=' + SINCE[:10],
                       '--json', 'number,title,createdAt,mergedAt,closedAt,headRefName,mergeCommit,state,additions,deletions,changedFiles']) or []
        raw = sh('gh', 'api', '--paginate', f'repos/{full}/actions/runs?created=>={SINCE[:10]}&per_page=100', '--jq',
                 '.workflow_runs[] | {id,name,event,conclusion,status,head_branch,head_sha,run_attempt,created_at,run_started_at,updated_at}')
        runs = [json.loads(l) for l in raw.splitlines() if l.startswith('{')]
    else:
        prs = json.load(open(f'{BASE}/gh-prs-{repo}.json'))
        runs = [json.loads(l) for l in open(f'{BASE}/gh-runs-{repo}.jsonl')]
    prby = {p['number']: p for p in prs}
    R = {}
    # merges on main (first parent)
    log = sh('git', 'log', '--first-parent', '--format=%H|%cI|%P|%s', '--since=' + SINCE, '--until=' + UNTIL, 'origin/main', cwd=path)
    merges = []; direct = 0
    for l in log.splitlines():
        h, c, ps, s = l.split('|', 3); ps = ps.split()
        if not inw(t(c)): continue
        if len(ps) < 2: direct += 1; continue
        m = re.search(r'#(\d+)', s); num = int(m.group(1)) if m else None
        bl = sh('git', 'log', '--format=%H|%cI|%aI|%P|%s', f'{ps[0]}..{ps[1]}', cwd=path).splitlines()
        commits = [x.split('|', 4) for x in bl]
        rel = [x for x in commits if len(x[3].split()) > 1 and RELEVEL.match(x[4])]
        pr = prby.get(num, {})
        br = pr.get('headRefName')
        pruns = [r for r in runs if r.get('event') == 'pull_request' and r.get('head_branch') == br] if br else []
        fin = [r for r in pruns if r['head_sha'] == ps[1]]
        fin_ok = [r for r in fin if r.get('conclusion') == 'success']
        ci_done = max((t(r['updated_at']) for r in fin_ok), default=None)
        first_commit = min((t(x[2]) for x in commits), default=None)
        head_commit = t(commits[0][1]) if commits else None
        merges.append({'pr': num, 'branch': br, 'merged': c, 'commits': len(commits), 'relevels': len(rel),
                       'open_to_merged': mins(t(pr.get('createdAt')), t(c)), 'first_commit_to_merged': mins(first_commit, t(c)),
                       'head_to_merged': mins(head_commit, t(c)),
                       'pr_runs': len(pruns), 'pr_runs_failed': sum(1 for r in pruns if r.get('conclusion') == 'failure'),
                       'pr_runs_superseded': sum(1 for r in pruns if r['head_sha'] != ps[1]),
                       'ci_min_total': round(sum(mins(t(r['run_started_at']), t(r['updated_at'])) or 0 for r in pruns), 1),
                       'ci_min_superseded': round(sum(mins(t(r['run_started_at']), t(r['updated_at'])) or 0 for r in pruns if r['head_sha'] != ps[1]), 1),
                       'final_ci_ok': bool(fin_ok), 'ci_done_to_merged': mins(ci_done, t(c)),
                       'size': (pr.get('additions', 0) or 0) + (pr.get('deletions', 0) or 0), 'title': (pr.get('title') or s)[:70]})
    R['merges'] = len(merges); R['direct_pushes'] = direct
    R['relevels'] = sum(m['relevels'] for m in merges); R['merges_with_relevel'] = sum(1 for m in merges if m['relevels'])
    R['merged_without_final_ci_ok'] = [m['pr'] for m in merges if not m['final_ci_ok']]
    for k in ('open_to_merged', 'first_commit_to_merged', 'head_to_merged', 'ci_done_to_merged', 'pr_runs', 'ci_min_total', 'ci_min_superseded', 'size'):
        R[k] = dist([m[k] for m in merges])
    # all runs in window
    rw = [r for r in runs if inw(t(r['created_at']))]
    R['runs'] = {'n': len(rw), 'by_event_conclusion': dict(Counter(f"{r['name']}/{r['event']}/{r.get('conclusion')}" for r in rw)),
                 'reruns': sum(1 for r in rw if (r.get('run_attempt') or 1) > 1),
                 'queue_min': dist([mins(t(r['created_at']), t(r['run_started_at'])) for r in rw if (r.get('run_attempt') or 1) == 1]),
                 'run_min': dist([mins(t(r['run_started_at']), t(r['updated_at'])) for r in rw if r.get('conclusion') in ('success', 'failure')]),
                 'run_min_by_event': {e: dist([mins(t(r['run_started_at']), t(r['updated_at'])) for r in rw if r['event'] == e and r.get('conclusion') in ('success', 'failure')]) for e in set(r['event'] for r in rw)},
                 'failed': [{'id': r['id'], 'name': r['name'], 'event': r['event'], 'branch': r['head_branch'], 'at': r['created_at'], 'min': mins(t(r['run_started_at']), t(r['updated_at']))} for r in rw if r.get('conclusion') == 'failure'],
                 'cancelled': sum(1 for r in rw if r.get('conclusion') == 'cancelled')}
    # PRs closed unmerged, and open
    R['prs_closed_unmerged'] = [p['number'] for p in prs if p.get('state') == 'CLOSED' and inw(t(p.get('closedAt')))]
    R['merge_rows'] = merges
    out['repos'][repo] = R
# checks
ck = defaultdict(lambda: {'n': 0, 'min': 0.0, 'failed': 0, 'lock_wait_min': 0.0, 'reasons': Counter()}); secs = defaultdict(list)
src = '/var/lib/agent-platform/checks.jsonl'
for l in open(src):
    try: r = json.loads(l)
    except Exception: continue
    if not inw(t(r.get('end'))): continue
    k = ck[r.get('host') or 'none']; k['n'] += 1; k['min'] += (r.get('seconds') or 0) / 60; k['lock_wait_min'] += (r.get('lock_wait_seconds') or 0) / 60
    if r.get('exit') not in (0, None): k['failed'] += 1
    if r.get('reason'): k['reasons'][r['reason']] += 1
    if r.get('exit') == 0 and r.get('command') == ['./check']: secs[r.get('host')].append((r.get('seconds') or 0) / 60)
out['checks'] = {h: {'n': v['n'], 'min': round(v['min'], 1), 'failed': v['failed'], 'lock_wait_min': round(v['lock_wait_min'], 1), 'reasons': dict(v['reasons']), 'full_check_ok_min': dist(secs.get(h, []))} for h, v in ck.items()}
# deliver
if LIVE:
    js = sh('journalctl', '-u', 'ap-deliver.service', '--since', A.strftime('%Y-%m-%d %H:%M:%S UTC'), '--until', Bn.strftime('%Y-%m-%d %H:%M:%S UTC'), '--no-pager', '-o', 'cat').splitlines()
else:
    js = open(f'{BASE}/ap-deliver.journal.jsonl').read().splitlines()
dv = []
for l in js:
    if not l.startswith('{'): continue
    try: r = json.loads(l)
    except Exception: continue
    if 'end' in r and inw(t(r.get('at'))): dv.append(r)
dv.sort(key=lambda r: r['at'])
out['deliver'] = {'runs': len(dv), 'by_end_code': dict(Counter(f"{r.get('end')}/{r.get('code')}" for r in dv)),
                  'cloud': dict(Counter((r.get('cloud') or {}).get('result') for r in dv)), 'pc': dict(Counter((r.get('pc') or {}).get('result') for r in dv))}
# merged -> installed lag for lifecycle-platform: each merge commit is installed by the first 'installed' record whose 'to' contains it
path = REPOS['lifecycle-platform']; lags = []
inst = [r for r in dv if r.get('end') == 'installed' and r.get('to')]
for m in out['repos']['lifecycle-platform']['merge_rows']:
    h = sh('git', 'log', '--first-parent', '--format=%H', '-1', '--until=' + m['merged'], 'origin/main', cwd=path).strip()
    m['sha'] = h[:8]; m['installed_at'] = None
    for r in inst:
        if t(r['at']) >= t(m['merged']) and subprocess.run(['git', 'merge-base', '--is-ancestor', h, r['to']], cwd=path).returncode == 0:
            m['installed_at'] = r['at']; m['merged_to_installed'] = mins(t(m['merged']), t(r['at'])); lags.append(m['merged_to_installed']); break
out['deliver']['merged_to_installed'] = dist(lags)
out['deliver']['not_installed_in_window'] = [m['pr'] for m in out['repos']['lifecycle-platform']['merge_rows'] if not m['installed_at']]
# refusal spans
spans = []; cur = None
for r in dv:
    key = r.get('code') if r.get('end') == 'refused' else None
    if key and (not cur or cur['code'] != key): cur = {'code': key, 'from': r['at'], 'to': r['at'], 'n': 1}; spans.append(cur)
    elif key: cur['to'] = r['at']; cur['n'] += 1
    else: cur = None
for s_ in spans: s_['min'] = mins(t(s_['from']), t(s_['to']))
out['deliver']['refusal_spans'] = spans
# agent runs
ag = defaultdict(lambda: {'n': 0, 'min': 0.0, 'tok': 0, 'states': Counter()})
seen = set()
for pat in ('/root/workspace/work/*/**/*.run.json', '/var/lib/agent-platform/units/*/*.run.json', '/var/lib/agent-platform/units/*/**/*.run.json'):
    for f in glob.glob(pat, recursive=True):
        rp = os.path.realpath(f)
        if rp in seen: continue
        seen.add(rp)
        try: j = json.load(open(f))
        except Exception: continue
        a, b = t(j.get('start')), t(j.get('end'))
        if not (inw(b) and a): continue
        tk = sum(v or 0 for v in (j.get('tokens') or {}).values() if isinstance(v, (int, float)))
        role = j.get('role') or 'none'
        k = ag[f"{j.get('runtime')}/{j.get('model')}/{role}"]; k['n'] += 1; k['min'] += (b - a).total_seconds() / 60; k['tok'] += tk; k['states'][j.get('state')] += 1
out['agent_runs'] = {k: {'n': v['n'], 'min': round(v['min'], 1), 'tok': v['tok'], 'states': dict(v['states'])} for k, v in sorted(ag.items(), key=lambda kv: -kv[1]['min'])}
print(json.dumps(out))
