"""E2c: what one real refresh (377 changed Palantir copies, 2026-12-05) does to (1) line-addressed citations
and (2) embedding spend, under file-level vs chunk-level invalidation. Read-only; old revisions come from
palantir/raw/superseded/<path>@<sha12>.md (verified against changes.jsonl old_sha). No network.
Usage: python3 -I -B e2c_revision_impact.py <corpus_root> <out.json>
"""
import hashlib, importlib.util, json, pathlib, re, shutil, sys, tempfile, collections
root = pathlib.Path(sys.argv[1]); out = sys.argv[2]
s = importlib.util.spec_from_file_location("be", root / "tools/build_embeddings.py"); be = importlib.util.module_from_spec(s); s.loader.exec_module(be)
ch = [json.loads(l) for l in (root / "palantir/index/changes.jsonl").read_text().splitlines() if l.strip()]
rec, dates = be.load_root_records(root, "palantir")
tmp = pathlib.Path(tempfile.mkdtemp(prefix="e2c-"))
res = {"changes": len(ch), "old_found_in_raw_superseded": 0, "old_sha_verified": 0}
tot_old_lines = same_line_same_text = 0; heading_changed = 0; title_changed = 0
old_chunks = new_chunks = new_chunks_text_unchanged = 0; new_chars = unchanged_chars = 0
files_any_line_shift = 0; api = 0; sections_retargeted = 0; sections_total = 0
def norm(x): return re.sub(r"\s+", " ", x).strip()
for x in ch:
    p = x["path"]; sup = root / ("palantir/raw/superseded/" + p[len("palantir/"):-3] + "@" + x["old_sha"][:12] + ".md")
    if not sup.is_file(): continue
    res["old_found_in_raw_superseded"] += 1
    ob = sup.read_bytes()
    if hashlib.sha256(ob).hexdigest() == x["old_sha"]: res["old_sha_verified"] += 1
    if "/api/" in p: api += 1
    old = ob.decode("utf-8", "replace").split("\n"); new = (root / p).read_text(errors="replace").split("\n")
    n = min(len(old), len(new)); same = sum(1 for i in range(n) if norm(old[i]) == norm(new[i]))
    tot_old_lines += len(old); same_line_same_text += same
    oh = [norm(l) for l in old if be.HEADING.match(l)]; nh = [norm(l) for l in new if be.HEADING.match(l)]
    if oh != nh: heading_changed += 1
    # a citation to each old heading section: does the same line range still start with that heading?
    for i, l in enumerate(old):
        if be.HEADING.match(l):
            sections_total += 1
            if i >= len(new) or norm(new[i]) != norm(l): sections_retargeted += 1
    if same < len(old): files_any_line_shift += 1
    # chunk-level: old chunks vs new chunks by embed_text
    (tmp / p).parent.mkdir(parents=True, exist_ok=True); (tmp / p).write_bytes(ob)
    _, _, oc = be.chunk_file(tmp, "palantir", p, rec.get(p, {}), dates)
    _, _, nc = be.chunk_file(root, "palantir", p, rec.get(p, {}), dates)
    oset = collections.Counter(c["embed_text"] for c in oc)
    old_chunks += len(oc); new_chunks += len(nc)
    for c in nc:
        new_chars += len(c["embed_text"])
        if oset[c["embed_text"]] > 0: oset[c["embed_text"]] -= 1; new_chunks_text_unchanged += 1; unchanged_chars += len(c["embed_text"])
shutil.rmtree(tmp)
res.update({"api_pages_among_changes": api, "files_with_changed_heading_set": heading_changed,
  "old_lines": tot_old_lines, "old_lines_whose_same_line_number_holds_same_text_now": same_line_same_text,
  "share_of_old_lines_retargeted_or_changed": round(1 - same_line_same_text / tot_old_lines, 3),
  "old_heading_sections": sections_total, "old_heading_sections_whose_line_no_longer_holds_that_heading": sections_retargeted,
  "files_where_any_line_moved_or_changed": files_any_line_shift,
  "chunks_after": new_chunks, "chunks_before": old_chunks, "chunks_after_with_identical_embed_text_as_before": new_chunks_text_unchanged,
  "share_of_re_embedded_chunks_that_were_unchanged (file-level sha invalidation)": round(new_chunks_text_unchanged / new_chunks, 3),
  "embed_chars_file_level": new_chars, "embed_chars_chunk_level": new_chars - unchanged_chars})
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n"); print(json.dumps(res, indent=1))
