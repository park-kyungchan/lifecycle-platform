import subprocess, re, json, sys
path = sys.argv[1]
def g(*a): return subprocess.run(['git', '-C', path, *a], capture_output=True, text=True)
log = g('log', '--first-parent', '--format=%H|%P', '--since=2026-12-07T14:30:00Z', '--until=2026-12-09T14:30:00Z', 'origin/main').stdout.splitlines()
RE = re.compile(r"^Merge (origin/main|remote-tracking branch 'origin/main'|branch 'main')")
n = same = diff = conflict = 0; bad = []
m_n = m_same = 0
for l in log:
    h, ps = l.split('|'); ps = ps.split()
    if len(ps) < 2: continue
    # the main merge itself: tree(M) vs merge-tree(P1, H)
    m_n += 1
    r = g('merge-tree', '--write-tree', ps[0], ps[1]); t = r.stdout.split('\n')[0].strip()
    if r.returncode == 0 and t == g('rev-parse', h + '^{tree}').stdout.strip(): m_same += 1
    for c in g('rev-list', '--merges', f'{ps[0]}..{ps[1]}').stdout.split():
        s = g('log', '-1', '--format=%s|%P', c).stdout.strip(); subj, par = s.rsplit('|', 1); par = par.split()
        if not RE.match(subj) or len(par) != 2: continue
        n += 1
        r = g('merge-tree', '--write-tree', par[1], par[0])
        t = r.stdout.split('\n')[0].strip(); real = g('rev-parse', c + '^{tree}').stdout.strip()
        if r.returncode != 0: conflict += 1; bad.append((c[:8], 'conflict'))
        elif t == real: same += 1
        else: diff += 1; bad.append((c[:8], 'differs'))
print(json.dumps({'main_merges': m_n, 'main_merge_tree_reproduced': m_same, 'relevel_commits': n, 'relevel_tree_reproduced': same, 'differs': diff, 'conflict': conflict, 'bad': bad}))
