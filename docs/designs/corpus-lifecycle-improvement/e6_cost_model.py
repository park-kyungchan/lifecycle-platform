"""E6: cost model from MEASURED corpus sizes and a price table that is an INPUT (prices.json beside this file).
No network, no spend. Token counts are chars/4 estimates (the corpus tools' own convention), not billed counts.
Usage: python3 -I -B e6_cost_model.py <corpus_root> <prices.json> <out.json>
"""
import importlib.util, json, pathlib, re, sys
root = pathlib.Path(sys.argv[1]); P = json.loads(pathlib.Path(sys.argv[2]).read_text()); out = sys.argv[3]
s = importlib.util.spec_from_file_location("be", root / "tools/build_embeddings.py"); be = importlib.util.module_from_spec(s); s.loader.exec_module(be)
T = lambda chars: chars / 4.0
files = []; 
for root_name, rel, rec, dates in be.discover_files(root, list(be.VALID_ROOTS)):
    _, _, cs = be.chunk_file(root, root_name, rel, rec, dates)
    files.append((rel, root_name, len((root / rel).read_bytes()), [len(c["embed_text"]) for c in cs], cs[0]["source_class"] if cs else ""))
n_chunks = sum(len(f[3]) for f in files); embed_tokens = sum(T(sum(f[3])) for f in files)
res = {"measured": {"files": len(files), "chunks": n_chunks, "embed_tokens_est": round(embed_tokens), "doc_tokens_est": round(sum(T(f[2]) for f in files))}}
e = P["embedding"]
res["embedding_full_build_usd"] = {k: round(embed_tokens / 1e6 * v, 2) for k, v in e.items()}
# contextual prefix: one generation call per chunk = instructions + document (or a window of it) + chunk -> ~OUT tokens
OUT = P["context_output_tokens"]; INSTR = 200
def ctx_cost(model, window_tokens=None, cache_hit=0.0):
    m = P["generation"][model]; inp = cached = 0.0
    for rel, rn, size, chunks, cls in files:
        d = T(size) if window_tokens is None else min(T(size), window_tokens)
        k = len(chunks)
        if k == 0: continue
        first = d + INSTR; rest = (k - 1) * (d + INSTR)
        cached += rest * cache_hit; inp += first + rest * (1 - cache_hit) + sum(T(c) for c in chunks)
    return {"input_tokens_M": round(inp / 1e6, 1), "cached_tokens_M": round(cached / 1e6, 1), "output_tokens_M": round(n_chunks * OUT / 1e6, 2),
            "usd": round(inp / 1e6 * m["batch_in"] + cached / 1e6 * m["batch_cached_in"] + n_chunks * OUT / 1e6 * m["batch_out"], 2)}
res["contextual_prefix_full_build"] = {}
for model in P["generation"]:
    res["contextual_prefix_full_build"][model] = {
        "whole_document_no_cache_hits": ctx_cost(model), "whole_document_90pct_implicit_cache_hits": ctx_cost(model, None, 0.9),
        "window_8k_tokens_no_cache_hits": ctx_cost(model, 8000), "window_2k_tokens_no_cache_hits": ctx_cost(model, 2000)}
big = sorted(files, key=lambda f: -T(f[2]) * len(f[3]))[:5]
res["largest_whole_document_products"] = [{"path": f[0], "doc_tokens_est": round(T(f[2])), "chunks": len(f[3]), "input_tokens_M_if_whole_doc_per_chunk": round(T(f[2]) * len(f[3]) / 1e6, 1)} for f in big]
res["files_over_embedding_or_context_limits"] = {"doc_over_200k_tokens": sum(1 for f in files if T(f[2]) > 200000), "doc_over_1M_tokens": sum(1 for f in files if T(f[2]) > 1000000)}
# transcripts re-made from video
secs = 0; n = 0; nodur = 0
for p in (root / "youtube").glob("*/*.md"):
    if p.name in ("README.md", "INDEX.md"): continue
    m = re.search(r"^duration:\s*\"?([0-9:]+)", p.read_text(errors="replace")[:1500], re.M)
    if not m: nodur += 1; continue
    parts = [int(x) for x in m.group(1).split(":")]; secs += sum(x * 60 ** i for i, x in enumerate(reversed(parts))); n += 1
v = P["video"]
tok_in = secs * v["tokens_per_second_default"]; tok_out = secs / 60 * v["output_tokens_per_minute"]
res["youtube_multimodal_remake"] = {"videos_with_duration": n, "without_duration": nodur, "hours": round(secs / 3600, 1), "input_tokens_M": round(tok_in / 1e6, 1), "output_tokens_M": round(tok_out / 1e6, 2),
    "over_45_min_needing_chunked_driver": None,
    "usd": {mname: round(tok_in / 1e6 * m["batch_in"] + tok_out / 1e6 * m["batch_out"], 2) for mname, m in P["generation"].items()}}
# monthly steady state
inc = P["steady_state"]
month_chunks = inc["new_or_changed_chunks_per_month"]
res["steady_state_monthly_usd"] = {
    "embedding_batch": round(month_chunks * (embed_tokens / n_chunks) / 1e6 * e["gemini-embedding-001 batch (Vertex list)"], 3),
    "context_flash_lite_window_8k": round(ctx_cost("gemini-3.5-flash-lite", 8000)["usd"] * month_chunks / n_chunks, 2),
    "new_videos_flash": round(inc["new_video_hours_per_month"] * 3600 * v["tokens_per_second_default"] / 1e6 * P["generation"]["gemini-3.8-flash (from 2027-01-01)"]["batch_in"] + inc["new_video_hours_per_month"] * 60 * v["output_tokens_per_minute"] / 1e6 * P["generation"]["gemini-3.8-flash (from 2027-01-01)"]["batch_out"], 2)}
c = P["cloud_sql_monthly_usd"]
res["cloud_sql_fixed_monthly_usd"] = {k: round(val + c["_ssd_per_gib"] * c["_assumed_gib"] + c["_backup_per_gib"] * c["_assumed_gib"], 2) for k, val in c.items() if not k.startswith("_")}
cr = P["credits"]
res["against_credits"] = {"monthly_developer_credit_usd": cr["monthly_usd"],
    "left_for_batch_after_cloud_sql": {k: round(cr["monthly_usd"] - val, 2) for k, val in res["cloud_sql_fixed_monthly_usd"].items()},
    "one_time_backfill_usd (embedding batch + context flash-lite 8k window)": round(res["embedding_full_build_usd"]["gemini-embedding-001 batch (Vertex list)"] + res["contextual_prefix_full_build"]["gemini-3.5-flash-lite"]["window_8k_tokens_no_cache_hits"]["usd"], 2),
    "free_trial_note": cr["free_trial_note"]}
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n"); print(json.dumps(res, indent=1))
