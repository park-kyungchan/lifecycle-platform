"""E1: decompose the 2/25 lexical baseline. Offline, standard library only, no network.

Builds BM25 (OR) over the SAME chunks the vector index is built from (tools/build_embeddings.py
discover_files + chunk_file, imported read-only) and scores the committed gold set with the SAME hit
rule as tools/eval_retrieval.py (same file, >=1 shared line). Nothing is installed or written to the
corpus. Usage: python3 -I -B e1_bm25_decompose.py <corpus_root> <out.json>
"""
import importlib.util, json, math, pathlib, re, sys, time, collections

root = pathlib.Path(sys.argv[1]); out = sys.argv[2]
def load(name, p):
    s = importlib.util.spec_from_file_location(name, p); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
be = load("be", root / "tools/build_embeddings.py")
ev = load("ev", root / "tools/eval_retrieval.py")
WORD = re.compile(r"[a-z0-9]+")
def stem(w):
    for suf in ("ations", "ation", "ingly", "ings", "ing", "edly", "ed", "ies", "es", "s"):
        if w.endswith(suf) and len(w) - len(suf) >= 4:
            return w[: len(w) - len(suf)]
    return w
def toks(t, st=False):
    ws = WORD.findall(t.lower())
    return [stem(w) for w in ws] if st else ws

t0 = time.time()
chunks = []  # (path, a, b, cls, text, embed_text)
for root_name, rel, rec, dates in be.discover_files(root, list(be.VALID_ROOTS)):
    _, _, cs = be.chunk_file(root, root_name, rel, rec, dates)
    for c in cs:
        chunks.append((c["path"], c["start_line"], c["end_line"], c["source_class"], c["embed_text"]))
build_s = time.time() - t0

class BM25:
    def __init__(self, docs, st):
        self.st = st; self.N = len(docs); self.post = collections.defaultdict(list); self.len = []
        for i, d in enumerate(docs):
            tf = collections.Counter(toks(d, st)); self.len.append(sum(tf.values()))
            for w, f in tf.items(): self.post[w].append((i, f))
        self.avg = sum(self.len) / max(self.N, 1)
    def search(self, q, k=200, allow=None):
        sc = collections.defaultdict(float); k1, b = 1.2, 0.75
        for w in set(q):
            pl = self.post.get(w)
            if not pl: continue
            idf = math.log(1 + (self.N - len(pl) + 0.5) / (len(pl) + 0.5))
            for i, f in pl:
                if allow is not None and not allow[i]: continue
                sc[i] += idf * f * (k1 + 1) / (f + k1 * (1 - b + b * self.len[i] / self.avg))
        return sorted(sc, key=lambda i: -sc[i])[:k]

docs = [c[4] for c in chunks]
idx = {False: BM25(docs, False), True: BM25(docs, True)}
gold = [json.loads(l) for l in (root / "ci/gold/retrieval.jsonl").read_text().splitlines() if l.strip()]
is_transcript = [c[3] in ("transcript", "talk transcript") for c in chunks]
not_transcript = [not x for x in is_transcript]
classes = collections.Counter(c[3] for c in chunks)

def rank_of(ids, row, per_file=3, file_level=False):
    seen = collections.Counter(); r = 0
    for i in ids:
        p, a, b = chunks[i][0], chunks[i][1], chunks[i][2]
        if seen[p] >= per_file: continue
        seen[p] += 1; r += 1
        for d in row["deciding"]:
            if d["path"] == p and (file_level or max(a, d["lines"][0]) <= min(b, d["lines"][1])): return r
        if r >= 10: break
    return None

def run(name, st, allow, qmap=None):
    res = {}
    for row in gold:
        q = qmap[row["id"]] if qmap else row["question"]
        args = [w for w in toks(q) if w not in ev.STOP]
        if st: args = [stem(w) for w in args]
        ids = idx[st].search(args, allow=allow)
        res[row["id"]] = {"range": rank_of(ids, row), "file": rank_of(ids, row, file_level=True),
                          "top5_classes": [chunks[i][3] for i in ids[:5]]}
    def frac(rows, key, k):
        rs = [res[r["id"]][key] for r in rows]; return [sum(1 for x in rs if x and x <= k), len(rs)]
    scored = [r for r in gold if r["class"] in ("documentation", "blog")]
    tr = [r for r in gold if r["class"] == "transcript"]
    return {"variant": name,
            "docs_blog_range_hit": {str(k): frac(scored, "range", k) for k in (3, 5, 10)},
            "docs_blog_file_hit": {str(k): frac(scored, "file", k) for k in (3, 5, 10)},
            "by_class_range_hit10": {c: frac([r for r in gold if r["class"] == c], "range", 10) for c in ("documentation", "blog", "transcript")},
            "transcript_rows_range_hit": {str(k): frac(tr, "range", k) for k in (3, 5, 10)},
            "docs_blog_rows_with_transcript_in_top5": sum(1 for r in scored if any(c in ("transcript", "talk transcript") for c in res[r["id"]]["top5_classes"])),
            "misses10": [r["id"] for r in scored if not (res[r["id"]]["range"] and res[r["id"]]["range"] <= 10)]}

ko_mixed = {  # Korean questions that keep the English product terms, as this host's users write
 "doc-auto-mute": "automation이 effect 실패 후 스스로 mute 되는 조건",
 "doc-auto-pause": "automation이 너무 많이 실행돼서 pause 된 경우",
 "doc-ontology-principles": "ontology design principles 우선순위",
 "doc-ontology-validation": "ontology 설계를 사람과 agent로 검증하는 방법",
 "doc-submission-criteria": "action 적용을 막는 submission criteria",
 "doc-budget": "project가 compute budget을 넘으면 어떻게 되나",
 "blog-contextual-retrieval": "embedding 전에 chunk에 context를 붙여 retrieval 개선",
 "doc-execution-identity": "automation은 어떤 user 권한으로 실행되나"}
ko_pure = {
 "doc-auto-mute": "자동화가 효과 실패 후 스스로 음소거되는 조건",
 "doc-auto-pause": "자동화가 너무 많이 실행되어 일시중지된 경우",
 "doc-ontology-principles": "온톨로지 설계 원칙의 우선순위",
 "doc-ontology-validation": "온톨로지 설계를 사람과 에이전트로 검증하는 방법",
 "doc-submission-criteria": "액션 적용을 막는 제출 기준",
 "doc-budget": "프로젝트가 컴퓨트 예산을 넘으면 어떻게 되나",
 "blog-contextual-retrieval": "임베딩 전에 청크에 문맥을 붙여 검색 개선",
 "doc-execution-identity": "자동화는 어떤 사용자 권한으로 실행되나"}
def run_ko(name, qmap):
    rows = [r for r in gold if r["id"] in qmap]; hit = 0; empty = 0
    for r in rows:
        args = [w for w in toks(qmap[r["id"]]) if w not in ev.STOP]
        if not args: empty += 1; continue
        rk = rank_of(idx[True].search([stem(w) for w in args], allow=not_transcript), r)
        hit += 1 if rk and rk <= 10 else 0
    return {"variant": name, "n": len(rows), "range_hit10": hit, "queries_with_no_searchable_token": empty}

result = {"corpus_chunks": len(chunks), "chunk_classes": dict(classes), "chunk_build_seconds": round(build_s, 1),
          "gold_rows": len(gold), "hit_rule": "same file and >=1 shared line (tools/eval_retrieval.py first_hit), per-file cap 3, top 10",
          "variants": [run("bm25_or_all_classes", False, None), run("bm25_or_all_classes_stem", True, None),
                       run("bm25_or_no_transcripts_stem", True, not_transcript)],
          "korean": [run_ko("korean_keeping_english_terms (stem, no transcripts)", ko_mixed), run_ko("korean_pure (stem, no transcripts)", ko_pure)]}
t1 = time.time(); idx[True].search(["ontology", "valid", "design", "agent"]); result["one_query_seconds"] = round(time.time() - t1, 4)
pathlib.Path(out).write_text(json.dumps(result, indent=1, ensure_ascii=False) + "\n")
print(json.dumps(result, indent=1, ensure_ascii=False))
