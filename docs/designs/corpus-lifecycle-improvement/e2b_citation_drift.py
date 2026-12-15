"""E2b: do historical corpus citations written in this host's designs/specs still name the text they named
when they were written? Read-only. For every 'corpus-path.md:a-b' in a git-tracked citing repo (origin/main):
cite time = author time of the citing line (git blame); corpus revision at that time = last corpus commit
before it; then compare the cited lines THEN with the same path:lines NOW (installed checkout).
Usage: python3 -I -B e2b_citation_drift.py <corpus_root> <out.json> <citing_repo> [<citing_repo> ...]
"""
import collections, json, pathlib, re, subprocess, sys
root = pathlib.Path(sys.argv[1]); out = sys.argv[2]; repos = sys.argv[3:]
def run(cwd, *a, text=True):
    return subprocess.run(["git", "-C", str(cwd), *a], capture_output=True, text=text, errors="replace" if text else None).stdout
CITE = re.compile(r"((?:palantir|anthropic|docs|youtube|github|philschmid|official)/[A-Za-z0-9_./@+-]+?\.md):(\d+)(?:[-–](\d+))?")
ever = set(p for p in run(root, "log", "--name-only", "--format=").split("\n") if p)
head_files = set(run(root, "ls-files").split("\n"))
former = {}
for name in ("palantir", "anthropic"):
    for l in (root / f"{name}/index/manifest.jsonl").read_text().splitlines():
        r = json.loads(l)
        for old in r.get("former") or []: former[old] = r["path"]
def norm(lines): return [re.sub(r"\s+", " ", x).strip() for x in lines]
cache_commit = {}; cache_blob = {}
def corpus_commit_before(ts):
    if ts not in cache_commit: cache_commit[ts] = run(root, "rev-list", "-1", f"--before=@{ts}", "HEAD").strip()
    return cache_commit[ts]
def blob(commit, path):
    k = (commit, path)
    if k not in cache_blob:
        p = subprocess.run(["git", "-C", str(root), "show", f"{commit}:{path}"], capture_output=True)
        cache_blob[k] = p.stdout.decode("utf-8", "replace").split("\n") if p.returncode == 0 else None
    return cache_blob[k]
rows = []; per_repo = {}
for repo in repos:
    repo = pathlib.Path(repo); ref = "origin/main"
    grep = run(repo, "grep", "-n", "-I", "-E", r"(palantir|anthropic|docs|youtube|github|philschmid|official)/[A-Za-z0-9_./@+-]+\.md:[0-9]+", ref, "--", "*.md", "*.json", "*.rs", "*.py", "*.toml")
    byfile = collections.defaultdict(list)
    for line in grep.split("\n"):
        m = re.match(r"[^:]+:([^:]+):(\d+):(.*)", line)
        if not m: continue
        f, n, text = m.group(1), int(m.group(2)), m.group(3)
        for c in CITE.finditer(text):
            p = c.group(1)
            if p in ever or p in former: byfile[f].append((n, p, int(c.group(2)), int(c.group(3) or c.group(2))))
    per_repo[repo.name] = {"citing_files": len(byfile), "citations": sum(len(v) for v in byfile.values())}
    for f, cites in byfile.items():
        bl = run(repo, "blame", "--line-porcelain", ref, "--", f); times = {}; cur = None
        for l in bl.split("\n"):
            m = re.match(r"[0-9a-f]{40} \d+ (\d+)", l)
            if m: cur = int(m.group(1))
            elif l.startswith("author-time ") and cur is not None: times[cur] = int(l.split()[1])
        for n, p, a, b in cites:
            ts = times.get(n); rec = {"repo": repo.name, "file": f, "line": n, "path": p, "a": a, "b": b, "cite_ts": ts}
            if a > b: rec["outcome"] = "malformed_range"; rows.append(rec); continue
            cmt = corpus_commit_before(ts) if ts else ""
            then = blob(cmt, p) if cmt else None
            now_path = p if p in head_files else former.get(p)
            rec["path_now"] = now_path if now_path != p else None
            if now_path is None or now_path not in head_files:
                rec["outcome"] = "unresolved_today_path_gone"; rows.append(rec); continue
            now = (root / now_path).read_text(errors="replace").split("\n")
            in_range_now = 1 <= a <= b <= len(now)
            if then is None:
                rec["outcome"] = "no_revision_at_cite_time" if in_range_now else "no_revision_at_cite_time_and_out_of_range_today"; rows.append(rec); continue
            if not (1 <= a <= b <= len(then)):
                rec["outcome"] = "out_of_range_at_cite_time"; rows.append(rec); continue
            t = norm(then[a - 1:b]); nw = norm(now[a - 1:b]) if in_range_now else None
            if nw == t: rec["outcome"] = "exact_via_former_path" if now_path != p else "exact"
            else:
                nn = norm(now); k = len(t); found = None
                if any(x for x in t):
                    for i in range(0, len(nn) - k + 1):
                        if nn[i:i + k] == t: found = i + 1; break
                if found: rec["outcome"] = "silently_shifted"; rec["now_at"] = [found, found + k - 1]
                elif not in_range_now: rec["outcome"] = "out_of_range_today"
                else: rec["outcome"] = "text_changed_under_same_lines"
            rows.append(rec)
cnt = collections.Counter(r["outcome"] for r in rows)
n = len(rows)
bad = [r for r in rows if r["outcome"] in ("silently_shifted", "text_changed_under_same_lines", "out_of_range_today", "unresolved_today_path_gone", "no_revision_at_cite_time_and_out_of_range_today")]
res = {"corpus_head": run(root, "rev-parse", "HEAD").strip(), "citing_repos": per_repo, "citations": n, "distinct_cited_ranges": len({(r["path"], r["a"], r["b"]) for r in rows}),
       "outcomes": dict(cnt), "not_reproducible_today_by_path_and_lines": len(bad), "share": round(len(bad) / n, 3) if n else None,
       "by_root": {k: dict(collections.Counter(r["outcome"] for r in rows if r["path"].split("/")[0] == k)) for k in sorted({r["path"].split("/")[0] for r in rows})},
       "examples": {o: [{k: r[k] for k in ("repo", "file", "line", "path", "a", "b", "now_at", "path_now") if k in r} for r in rows if r["outcome"] == o][:4] for o in cnt}}
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n")
pathlib.Path(out.replace(".json", ".rows.jsonl")).write_text("".join(json.dumps(r) + "\n" for r in rows))
print(json.dumps(res, indent=1))
