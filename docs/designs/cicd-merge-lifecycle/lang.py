import subprocess, json, sys, re
from collections import Counter, defaultdict
path, SINCE, UNTIL = sys.argv[1], sys.argv[2], sys.argv[3]
def g(*a): return subprocess.run(['git', *a], cwd=path, capture_output=True, text=True).stdout.strip()
def cls(f):
    if f.startswith('engine/'): return 'engine'
    if f.endswith('.rs') or f.startswith('crates/') or f in ('Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml'): return 'rust'
    if f.endswith(('.ts', '.tsx', '.js', '.mjs')) or f.endswith(('package.json', 'bun.lock', 'tsconfig.json')): return 'typescript'
    if f.endswith('.py'): return 'python'
    if f.startswith('.github/') or f == 'check' or f.startswith('ci/'): return 'ci'
    if f.startswith(('docs/',)) or f == 'README.md': return 'docs'
    if f.startswith(('content/', 'specs/')) or f.endswith('.md'): return 'content_specs'
    if f.endswith(('.sh',)) or f.startswith(('scripts/', 'host/', 'deploy/')): return 'shell_host'
    if f.endswith('.json') or f.endswith('.toml') or f.endswith('.yml'): return 'data'
    return 'other'
rows = []; combo = Counter()
for l in g('log', '--first-parent', '--format=%H|%P|%s', '--since=' + SINCE, '--until=' + UNTIL, 'origin/main').splitlines():
    h, ps, s = l.split('|', 2); ps = ps.split()
    if len(ps) < 2: continue
    files = g('diff', '--name-only', ps[0], h).splitlines()
    c = Counter(cls(f) for f in files)
    key = '+'.join(sorted(k for k in c if k in ('rust', 'engine', 'python', 'typescript'))) or 'no-code:' + '+'.join(sorted(c))
    combo[key] += 1
    m = re.search(r'#(\d+)', s); rows.append((int(m.group(1)) if m else None, dict(c)))
print(json.dumps({'merges': len(rows), 'by_language_set': combo.most_common(), 'no_rust_no_engine': sum(1 for _, c in rows if not c.get('rust') and not c.get('engine')),
                  'no_python': sum(1 for _, c in rows if not c.get('python')), 'engine_touched': sum(1 for _, c in rows if c.get('engine'))}))
