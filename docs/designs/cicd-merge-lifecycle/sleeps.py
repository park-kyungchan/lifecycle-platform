import json, glob, os, re, sys, datetime as D
A, Bn = sys.argv[1], sys.argv[2]
res = {}
for f in glob.glob('/root/.claude/projects/*/*.jsonl'):
    if os.path.getmtime(f) < D.datetime.fromisoformat(A.replace('Z', '+00:00')).timestamp(): continue
    sl = 0; n = 0; turns = 0; watch = 0; usage_in = 0; first = last = None; polls = 0; cache_read_poll = 0
    pending_poll = False
    for l in open(f, errors='replace'):
        if '"timestamp"' not in l: continue
        try: j = json.loads(l)
        except Exception: continue
        ts = j.get('timestamp') or ''
        if not (A <= ts < Bn) or j.get('isSidechain'): continue
        m = j.get('message') or {}
        if j.get('type') == 'assistant':
            turns += 1; first = first or ts; last = ts
            u = m.get('usage') or {}
            tot = (u.get('cache_read_input_tokens') or 0) + (u.get('input_tokens') or 0) + (u.get('cache_creation_input_tokens') or 0)
            usage_in += tot
            c = m.get('content')
            if isinstance(c, list):
                for b in c:
                    if isinstance(b, dict) and b.get('type') == 'tool_use':
                        txt = ((b.get('input') or {}).get('command') or (b.get('input') or {}).get('code') or '')
                        ss = [int(x) for x in re.findall(r'\bsleep (\d+)', txt)] + [int(x) // 1000 for x in re.findall(r'sleep\((\d+)\)', txt)]
                        if ss or re.search(r'gh pr checks|gh run watch|ap status --wait|--watch', txt):
                            n += 1; sl += sum(ss); polls += 1; cache_read_poll += tot
    if turns < 100: continue
    res[os.path.basename(os.path.dirname(f)).replace('-root-workspace-work-', '')[:40] + '/' + os.path.basename(f)[:8]] = {'assistant_msgs': turns, 'first': first, 'last': last, 'wait_calls': n, 'sleep_min': round(sl / 60, 1), 'ctx_tokens_read_all_M': round(usage_in / 1e6, 1), 'ctx_tokens_read_on_wait_calls_M': round(cache_read_poll / 1e6, 1)}
print(json.dumps(res, indent=0))
