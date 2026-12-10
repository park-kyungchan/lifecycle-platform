import subprocess, json, sys, re
path = sys.argv[1]; SINCE, UNTIL = sys.argv[2], sys.argv[3]
def g(*a): return subprocess.run(['git', *a], cwd=path, capture_output=True, text=True).stdout.strip()
rows = []
for l in g('log', '--first-parent', '--format=%H|%P|%s', '--since=' + SINCE, '--until=' + UNTIL, 'origin/main').splitlines():
    h, ps, s = l.split('|', 2); ps = ps.split()
    if len(ps) < 2: continue
    p1, H = ps
    br = g('rev-list', '--first-parent', f'{p1}..{H}').splitlines()
    allc = g('rev-list', f'{p1}..{H}').splitlines()
    # fork point: oldest commit reachable from H not from p1, following the branch's own line
    own = [c for c in g('rev-list', '--no-merges', f'{p1}..{H}').splitlines()]
    if not own: continue
    oldest = own[-1]; b0 = g('rev-parse', oldest + '^')
    relevels = [c for c in g('rev-list', '--merges', '--first-parent', f'{p1}..{H}').splitlines()]
    pr_files = set(g('diff', '--name-only', p1, h).splitlines())
    main_files = set(g('diff', '--name-only', b0, p1).splitlines()) if b0 != p1 else set()
    ov = sorted(pr_files & main_files)
    main_merges = len(g('rev-list', '--first-parent', f'{b0}..{p1}').splitlines())
    # is a mechanical merge of the PR's own commits onto p1 clean? approximate: merge-tree of p1 and the pre-relevel own head is not recoverable; use file overlap
    m = re.search(r'#(\d+)', s)
    rows.append({'pr': int(m.group(1)) if m else None, 'relevels': len(relevels), 'main_moved_by': main_merges, 'pr_files': len(pr_files), 'overlap': len(ov), 'overlap_files': ov[:6]})
tot = {'merges': len(rows), 'relevels': sum(r['relevels'] for r in rows), 'merges_main_moved': sum(1 for r in rows if r['main_moved_by']),
       'merges_with_file_overlap': sum(1 for r in rows if r['overlap']), 'relevels_on_merges_without_overlap': sum(r['relevels'] for r in rows if not r['overlap']),
       'relevels_on_merges_with_overlap': sum(r['relevels'] for r in rows if r['overlap'])}
from collections import Counter
c = Counter(f for r in rows for f in r['overlap_files'])
print(json.dumps({'total': tot, 'top_overlap_files': c.most_common(12), 'rows': [r for r in rows if r['overlap'] or r['relevels']]}, indent=0))
