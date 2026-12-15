"""E9: offline semantic retrieval with an open local embedding model (no cloud, no credential, no spend).
  embed: chunks of the corpus (the corpus' own chunker) -> float16 matrix, on CPU
  eval:  committed gold set + evaluator fixtures (Korean translations, first-proof questions):
         BM25, local-semantic, RRF hybrid; same hit rule as tools/eval_retrieval.py
Usage: python e9_pc_local_semantic.py embed <corpus_root> <workdir> [model]
       python e9_pc_local_semantic.py eval  <corpus_root> <workdir> <fixtures_dir> <out.json> [model]
"""
import collections, importlib.util, json, math, os, pathlib, re, sys, time
mode, root, work = sys.argv[1], pathlib.Path(sys.argv[2]), pathlib.Path(sys.argv[3])
def load(name, p):
    s = importlib.util.spec_from_file_location(name, p); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
be = load("be", root / "tools/build_embeddings.py")
SUBSET = tuple(p for p in os.environ.get("E9_SUBSET", "").split(",") if p)   # optional: path prefixes of a declared sub-corpus
def chunks_of():
    out = []
    for root_name, rel, rec, dates in be.discover_files(root, list(be.VALID_ROOTS)):
        if SUBSET and not rel.startswith(SUBSET): continue
        _, _, cs = be.chunk_file(root, root_name, rel, rec, dates)
        out.extend((c["path"], c["start_line"], c["end_line"], c["source_class"], c["embed_text"]) for c in cs)
    return out
import numpy as np
if mode == "embed":
    model_name = sys.argv[4] if len(sys.argv) > 4 else "intfloat/multilingual-e5-small"
    tag = model_name.split("/")[-1]
    import torch
    from sentence_transformers import SentenceTransformer
    torch.set_num_threads(int(os.environ.get("E9_THREADS", "12")))
    chunks = chunks_of(); n = len(chunks)
    m = SentenceTransformer(model_name, device="cpu"); m.max_seq_length = int(os.environ.get("E9_MAXLEN", "512"))
    dim = m.get_sentence_embedding_dimension()
    order = sorted(range(n), key=lambda i: len(chunks[i][4]))            # length-sorted batches
    mat_path = work / f"emb-{tag}.f16.npy"; done_path = work / f"emb-{tag}.done"
    mat = np.lib.format.open_memmap(mat_path, mode="r+" if mat_path.exists() else "w+", dtype=np.float16, shape=(n, dim))
    start = int(done_path.read_text()) if done_path.exists() else 0
    t0 = time.time(); B = 64
    for s0 in range(start, n, B):
        idx = order[s0:s0 + B]
        v = m.encode(["passage: " + chunks[i][4] for i in idx], batch_size=B, normalize_embeddings=True, show_progress_bar=False)
        mat[idx] = v.astype(np.float16)
        if (s0 // B) % 20 == 0:
            mat.flush(); done_path.write_text(str(s0 + B))
            print(f"{s0 + B}/{n} {round((s0 + B - start) / (time.time() - t0), 1)} chunks/s", flush=True)
    mat.flush(); done_path.write_text(str(n))
    (work / f"emb-{tag}.meta.json").write_text(json.dumps({"model": model_name, "dim": dim, "chunks": n, "seconds": round(time.time() - t0), "threads": torch.get_num_threads(), "prefix": "passage: / query: ", "max_seq_length": m.max_seq_length, "note": os.environ.get("E9_NOTE", ""),
        "corpus_commit": os.popen(f"git -C {root} rev-parse HEAD").read().strip()}))
    print("EMBED DONE", n, round(time.time() - t0), "s", flush=True)
    sys.exit(0)
# ---------------- eval ----------------
fx = pathlib.Path(sys.argv[4]); out = sys.argv[5]; model_name = sys.argv[6] if len(sys.argv) > 6 else "intfloat/multilingual-e5-small"; tag = model_name.split("/")[-1]
ev = load("ev", root / "tools/eval_retrieval.py")
chunks = chunks_of(); n = len(chunks)
WORD = re.compile(r"[a-z0-9]+")
def stem(w):
    for suf in ("ations", "ation", "ingly", "ings", "ing", "edly", "ed", "ies", "es", "s"):
        if w.endswith(suf) and len(w) - len(suf) >= 4: return w[: len(w) - len(suf)]
    return w
def toks(t): return [stem(w) for w in WORD.findall(t.lower())]
post = collections.defaultdict(list); dl = []
for i, c in enumerate(chunks):
    tf = collections.Counter(toks(c[4])); dl.append(sum(tf.values()))
    for w, f in tf.items(): post[w].append((i, f))
avg = sum(dl) / n
def bm25(q, allow, k=200):
    sc = collections.defaultdict(float)
    for w in {stem(x) for x in WORD.findall(q.lower()) if x not in ev.STOP}:
        pl = post.get(w)
        if not pl: continue
        idf = math.log(1 + (n - len(pl) + 0.5) / (len(pl) + 0.5))
        for i, f in pl:
            if allow[i]: sc[i] += idf * f * 2.2 / (f + 1.2 * (0.25 + 0.75 * dl[i] / avg))
    return sorted(sc, key=lambda i: -sc[i])[:k]
mat = np.load(work / f"emb-{tag}.f16.npy", mmap_mode="r").astype(np.float32)
from sentence_transformers import SentenceTransformer
m = SentenceTransformer(model_name, device="cpu")
qtimes = []
def sem(q, allow, k=200):
    t = time.time(); v = m.encode(["query: " + q], normalize_embeddings=True)[0]; s = mat @ v; s[~allow] = -9; top = np.argpartition(-s, k)[:k]; r = [int(i) for i in top[np.argsort(-s[top])]]; qtimes.append(time.time() - t); return r
def rrf(a, b, k=200):
    sc = collections.defaultdict(float)
    for lst in (a, b):
        for r, i in enumerate(lst, 1): sc[i] += 1.0 / (60 + r)
    return sorted(sc, key=lambda i: -sc[i])[:k]
tr = np.array([c[3] in ("transcript", "talk transcript") for c in chunks]); ALL = np.ones(n, bool); NOTR = ~tr
def rank_of(ids, row):
    seen = collections.Counter(); r = 0
    for i in ids:
        p, a, b = chunks[i][0], chunks[i][1], chunks[i][2]
        if seen[p] >= 3: continue
        seen[p] += 1; r += 1
        for d in row["deciding"]:
            if d["path"] == p and max(a, d["lines"][0]) <= min(b, d["lines"][1]): return r
        if r >= 10: break
    return None
gold = [json.loads(l) for l in (root / "ci/gold/retrieval.jsonl").read_text().splitlines() if l.strip()]
ko = json.loads((fx / "korean_questions.json").read_text())
fp = [json.loads(l) for l in (fx / "firstproof_questions.jsonl").read_text().splitlines() if l.strip()]
def score(rows, qof, allow):
    res = {"bm25": [], "semantic": [], "hybrid": []}; top5tr = 0
    for r in rows:
        q = qof(r); b = bm25(q, allow); s = sem(q, allow); h = rrf(b, s)
        res["bm25"].append(rank_of(b, r)); res["semantic"].append(rank_of(s, r)); res["hybrid"].append(rank_of(h, r))
        top5tr += any(tr[i] for i in h[:5])
    o = {name: {str(k): [sum(1 for x in rs if x and x <= k), len(rs)] for k in (3, 5, 10)} for name, rs in res.items()}
    o["hybrid_misses10"] = [r["id"] for r, x in zip(rows, res["hybrid"]) if not (x and x <= 10)]
    o["rows_with_transcript_in_hybrid_top5"] = int(top5tr)
    return o
docs = [r for r in gold if r["class"] in ("documentation", "blog")]; talks = [r for r in gold if r["class"] == "transcript"]
result = {"sub_corpus_prefixes": list(SUBSET) or None, "model": json.loads((work / f"emb-{tag}.meta.json").read_text()), "chunks": n, "hit_rule": "same file and >=1 shared line; per-file cap 3; rank cut 10",
  "gold_docs_blog_en": {"all_classes": score(docs, lambda r: r["question"], ALL), "no_transcripts": score(docs, lambda r: r["question"], NOTR)},
  "gold_transcript_rows_en (supporting)": score(talks, lambda r: r["question"], ALL),
  "gold_docs_blog_korean_pure": {"all_classes": score(docs, lambda r: ko[r["id"]], ALL), "no_transcripts": score(docs, lambda r: ko[r["id"]], NOTR)},
  "firstproof_en": {"all_classes": score(fp, lambda r: r["question"], ALL), "no_transcripts": score(fp, lambda r: r["question"], NOTR)},
  "firstproof_korean_pure": {"no_transcripts": score(fp, lambda r: r["question_ko"], NOTR)},
  "query_seconds_median (embed + scan)": round(sorted(qtimes)[len(qtimes) // 2], 3)}
pathlib.Path(out).write_text(json.dumps(result, indent=1, ensure_ascii=False) + "\n"); print(json.dumps(result, indent=1, ensure_ascii=False))
