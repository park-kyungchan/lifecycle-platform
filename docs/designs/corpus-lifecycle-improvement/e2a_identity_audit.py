"""E2a: can the installed corpus be mapped onto Publisher/Feed -> SourceItem -> SourceRevision -> EvidenceSpan
with the identity rules the interview proposes? Read-only; standard library + git plumbing; no network.
Usage: python3 -I -B e2a_identity_audit.py <corpus_root> <out.json>
"""
import collections, hashlib, json, pathlib, re, subprocess, sys
root = pathlib.Path(sys.argv[1]); out = sys.argv[2]
def jl(p):
    return [json.loads(l) for l in (root / p).read_text().splitlines() if l.strip()]
def git(*a):
    return subprocess.run(["git", "-C", str(root), *a], capture_output=True, text=True, errors="replace").stdout
def fm(path):
    d = {}
    try: lines = (root / path).read_text(errors="replace").split("\n")
    except OSError: return d
    if not lines or lines[0].strip() != "---": return d
    for l in lines[1:80]:
        if l.strip() == "---": break
        m = re.match(r"([A-Za-z_][\w-]*):\s*(.*)", l)
        if m: d[m.group(1)] = m.group(2).strip().strip('"')
    return d
def norm_url(u):
    u = (u or "").strip().lower()
    u = re.sub(r"^https?://(www\.)?", "", u); u = u.split("#")[0].split("?")[0].rstrip("/")
    return u
res = {}
for name in ("palantir", "anthropic"):
    man = jl(f"{name}/index/manifest.jsonl"); r = {}
    r["records"] = len(man); r["class"] = dict(collections.Counter(x.get("class") for x in man))
    copies = [x for x in man if x.get("class") not in ("index", "raw", "map", None) or x.get("source")]
    with_src = [x for x in man if x.get("source")]
    r["with_source_url"] = len(with_src)
    r["former_nonempty"] = sum(1 for x in man if x.get("former"))
    r["former_total_old_paths"] = sum(len(x.get("former") or []) for x in man)
    r["same_as"] = sum(1 for x in man if x.get("same_as"))
    r["keys"] = sorted({k for x in man for k in x})
    by_src = collections.defaultdict(list)
    for x in with_src: by_src[norm_url(x["source"])].append(x["path"])
    multi = {k: v for k, v in by_src.items() if len(v) > 1}
    r["source_urls_with_more_than_one_path"] = len(multi)
    r["paths_sharing_a_source_url"] = sum(len(v) for v in multi.values())
    r["multi_path_examples"] = [v[:3] for v in list(multi.values())[:3]]
    by_sha = collections.defaultdict(list)
    for x in man:
        if x.get("sha256") and x.get("class") not in ("index", "raw") and not str(x["path"]).startswith(f"{name}/raw/") and not str(x["path"]).startswith(f"{name}/index/"):
            by_sha[x["sha256"]].append(x["path"])
    r["identical_bytes_groups"] = sum(1 for v in by_sha.values() if len(v) > 1)
    # no-source copies under searched dirs
    searched = [x for x in man if re.match(rf"{name}/(docs|writing|talks)/", x["path"]) and x["path"].endswith(".md")]
    r["searched_md"] = len(searched)
    r["searched_md_without_source"] = sum(1 for x in searched if not x.get("source"))
    r["searched_md_without_copied_date"] = sum(1 for x in searched if not x.get("copied"))
    res[name + "_manifest"] = r
# revisions: palantir changes.jsonl old_sha -> new_sha; is the old revision recoverable, and from where?
ch = jl("palantir/index/changes.jsonl"); rr = {"change_records": len(ch), "paths": len({x["path"] for x in ch}), "dates": dict(collections.Counter(x.get("date") for x in ch))}
rec_git = 0; not_rec = []; new_is_head = 0
for x in ch[:400]:
    p = x["path"]; shas = set()
    commits = git("log", "--format=%H", "--follow", "--", p).split()
    for cmt in commits[:12]:
        blob = subprocess.run(["git", "-C", str(root), "show", f"{cmt}:{p}"], capture_output=True).stdout
        shas.add(hashlib.sha256(blob).hexdigest())
    if x["old_sha"] in shas: rec_git += 1
    else: not_rec.append(p)
    f = root / p
    if f.is_file() and hashlib.sha256(f.read_bytes()).hexdigest() == x["new_sha"]: new_is_head += 1
rr["old_revision_recoverable_from_git_history_of_same_path"] = rec_git
rr["old_revision_not_found_in_git"] = len(not_rec); rr["not_found_examples"] = not_rec[:5]
rr["new_sha_is_current_file"] = new_is_head
res["palantir_revisions"] = rr
# git-level truth: how often were copies modified in place (a revision) vs added, by top dir
mods = collections.Counter(); adds = collections.Counter(); dels = collections.Counter(); ren = collections.Counter()
for line in git("log", "--no-merges", "--name-status", "--format=", "-M").split("\n"):
    parts = line.split("\t")
    if len(parts) < 2: continue
    st = parts[0][0]; p = parts[-1]
    if not p.endswith(".md"): continue
    top = "/".join(p.split("/")[:2]) if p.split("/")[0] in ("palantir", "anthropic") else p.split("/")[0]
    {"M": mods, "A": adds, "D": dels, "R": ren}.get(st, collections.Counter())[top] += 1
res["git_history_md"] = {"modified_in_place": dict(mods), "added": dict(adds), "deleted": dict(dels), "renamed": dict(ren)}
# talks provenance
ts = collections.Counter(); wm = collections.Counter(); vids = {}
for p in sorted((root / "palantir/talks").glob("*/*.md")):
    if p.name in ("README.md", "INDEX.md"): continue
    d = fm(p.relative_to(root)); ts[d.get("transcript_source", "(missing)")] += 1; wm[d.get("writer_model", "(missing)")] += 1
    vids[d.get("video_id")] = str(p.relative_to(root))
readme = (root / "palantir/talks/README.md").read_text().split("\n")
claim = [(i + 1, l[:160]) for i, l in enumerate(readme) if "Every transcript here was made by Gemini" in l]
res["palantir_talks"] = {"files": sum(ts.values()), "transcript_source": dict(ts), "writer_model": dict(wm), "readme_claim_line": claim}
# youtube identity
yt = collections.Counter(); caps = collections.Counter(); yv = collections.defaultdict(list); nofetched = 0
for p in sorted((root / "youtube").glob("*/*.md")):
    if p.name in ("README.md", "INDEX.md"): continue
    d = fm(p.relative_to(root)); yt[p.parent.name] += 1; caps[d.get("captions", "(missing)")] += 1
    yv[d.get("video_id")].append(str(p.relative_to(root)))
    if not d.get("fetched"): nofetched += 1
res["youtube"] = {"files": dict(yt), "captions": dict(caps), "video_ids_in_two_files": sum(1 for v in yv.values() if len(v) > 1),
                  "video_ids_also_in_palantir_talks": sorted(set(yv) & set(vids))[:10], "without_fetched": nofetched,
                  "revision_marker": "front matter has fetched + captions kind; no caption-track digest or prior revision kept (tools/youtube_build.py rewrites the file)"}
# other roots: is there a machine-readable source url + copy date per file?
other = {}
for top in ("docs", "github", "philschmid", "official"):
    fs = [p for p in git("ls-files", top).split("\n") if p.endswith(".md") and "/raw/" not in p and not p.endswith("README.md")]
    have = 0; date = 0
    for p in fs:
        d = fm(p)
        if any(k in d for k in ("source_url", "url", "source")): have += 1
        if any(k in d for k in ("date_copied", "copied", "fetched")): date += 1
    other[top] = {"md": len(fs), "front_matter_source_url": have, "front_matter_copy_date": date}
res["other_roots"] = other
# routes bound to a revision already? (basis sha256)
routes = jl("palantir/index/routes.jsonl"); cur = {}
stale = 0; nobasis = 0
for r in routes:
    b = r.get("basis") or []
    if not b: nobasis += 1; continue
    for e in b:
        p = e["path"]
        if p not in cur:
            f = root / p; cur[p] = hashlib.sha256(f.read_bytes()).hexdigest() if f.is_file() else None
        if cur[p] != e["sha256"]: stale += 1; break
res["palantir_routes"] = {"routes": len(routes), "without_basis_sha": nobasis, "basis_sha_ne_current_file": stale}
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n"); print(json.dumps(res, indent=1))
