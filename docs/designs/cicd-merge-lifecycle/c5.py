import json, subprocess, sys
def search(ot):
    rows = []; cont = None
    while True:
        req = {'object_type': ot, 'limit': 1000}
        if cont: req['continuation'] = cont
        d = json.loads(subprocess.run(['ont', 'search'], input=json.dumps(req), capture_output=True, text=True).stdout)['result']
        for o in d['objects']:
            p = {k: (v['value'].get('native_key') if isinstance(v.get('value'), dict) and 'native_key' in v['value'] else v.get('value')) for k, v in o['head']['fields'].items() if v.get('kind') == 'value'}
            p['_key'] = o['id']['native_key']; rows.append(p)
        cont = d.get('continuation')
        if not cont: break
    return rows
rv = search('review'); us = search('unit')
acc = {}
for r in rv:
    if r.get('kind') == 'packet' and r.get('status') == 'closed' and r.get('verdict') == 'accept' and r.get('head'):
        acc.setdefault(r['head'], []).append(r.get('closed_at') or '')
unit_by_pr = {}
for u in us:
    if u.get('pull_request'): unit_by_pr[(str(u.get('repository')), str(u.get('pull_request')))] = u
out = {}
for repo, path in (('lifecycle-platform', '/root/workspace/platforms/lifecycle-platform'), ('academy-platform', '/root/workspace/platforms/academy-platform'), ('lifecycle-corpus', '/root/workspace/external/reference-docs')):
    log = subprocess.run(['git', 'log', '--first-parent', '--format=%H|%cI|%P|%s', '--since=2026-12-07T14:30:00Z', '--until=2026-12-09T14:30:00Z', 'origin/main'], cwd=path, capture_output=True, text=True).stdout.splitlines()
    n = ok = before = unit = 0; miss = []
    import re, datetime as D
    for l in log:
        h, c, ps, s = l.split('|', 3); ps = ps.split()
        if len(ps) < 2: continue
        n += 1
        ct = D.datetime.fromisoformat(c).astimezone(D.timezone.utc).strftime('%Y-%m-%dT%H:%M:%SZ')
        a = acc.get(ps[1])
        if a:
            ok += 1
            if min(a) <= ct: before += 1
        else: miss.append(re.search(r'#(\d+)', s).group(1))
        m = re.search(r'#(\d+)', s)
        if m and any(k[1].endswith('/' + m.group(1)) or k[1] == m.group(1) for k in unit_by_pr if repo in k[0]): unit += 1
    out[repo] = {'merges': n, 'head_has_accept_review': ok, 'accept_closed_before_merge': before, 'merge_is_a_unit': unit, 'missing': miss[:20]}
print(json.dumps(out)); print('units with pull_request', len(unit_by_pr), list(unit_by_pr.items())[0][0] if unit_by_pr else None)
print('units merged_at in W0', sum(1 for u in us if '2026-12-07T14:30:00Z' <= (u.get('merged_at') or '') < '2026-12-09T14:30:00Z'), 'state merged ended_at in W0', sum(1 for u in us if u.get('state') in ('merged','done','used') and '2026-12-07T14:30:00Z' <= (u.get('ended_at') or '') < '2026-12-09T14:30:00Z'))
