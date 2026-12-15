"""E7: the interview's E2E case driven through the CURRENT tools' own entry points on throwaway fixtures
(tools/find.py main, tools/build_embeddings.py main, tools/refresh/common.py diff), with an injected fake
embedder: zero network, zero spend, nothing written outside a temp directory.
Usage: python3 -I -B e7_current_tools_e2e.py <corpus_root> <out.json>
"""
import contextlib, hashlib, importlib.util, io, json, pathlib, shutil, sqlite3, sys, tempfile
root = pathlib.Path(sys.argv[1]); out = sys.argv[2]
def load(name, p):
    s = importlib.util.spec_from_file_location(name, p); m = importlib.util.module_from_spec(s); s.loader.exec_module(m); return m
be = load("be", root / "tools/build_embeddings.py"); find = load("find", root / "tools/find.py")
DIM = 768
def unit(i):
    v = [0.0] * DIM; v[i % DIM] = 1.0; return v
def run_find(argv, r, embed):
    buf = io.BytesIO(); o = io.TextIOWrapper(buf, encoding="utf-8"); e = io.StringIO()
    with contextlib.redirect_stdout(o), contextlib.redirect_stderr(e):
        code = find.main(argv, root=r, embed_fn=embed)
    o.flush(); return code, buf.getvalue().decode(), e.getvalue()
def hit_lines(text): return [l for l in text.split("\n") if find.re.match(r"\S.*\.md:[0-9]+-[0-9]+ · ", l)]
res = {}
tmp = pathlib.Path(tempfile.mkdtemp(prefix="e7-"))
try:
    # ---------- T1 + T2: a revised page and a withdrawn page against an index that was not rebuilt ----------
    r = tmp / "primary"; shutil.copytree(root / "ci/fixtures/palantir/valid", r)
    DOC = "palantir/docs/widgetry/ledger/overview.md"
    db = r / "vectors.sqlite"; conn = be.init_db(db)
    doc_lines = (r / DOC).read_text().split("\n")
    conn.execute("INSERT INTO files(path,root,sha256,line_count,chunk_count,indexed_at) VALUES (?,?,?,?,?,?)", (DOC, "palantir", hashlib.sha256((r / DOC).read_bytes()).hexdigest(), len(doc_lines), 1, "2026-12-08T10:00:00Z"))
    conn.execute("INSERT INTO chunks(path,root,start_line,end_line,heading,source_class,doc_date,sha256,preview,embedding) VALUES (?,?,?,?,?,?,?,?,?,?)",
                 (DOC, "palantir", 7, 9, "Ledger overview", "documentation", "copied 2026-01-15", hashlib.sha256((r / DOC).read_bytes()).hexdigest(), "x", be.pack_vector(unit(0))))
    conn.commit(); conn.close()
    q = ["zzzunmatchedword", "--hybrid", "--vector-db", str(db), "--max", "3"]
    code, text, err = run_find(q, r, lambda t: unit(0))
    before = hit_lines(text); a, b = 7, 9
    then_text = "\n".join(doc_lines[a - 1:b])
    replica = tmp / "pc-replica"; shutil.copytree(r, replica)          # an offline replica taken now
    # the publisher revises the page: a new heading and 12 new lines above the old text (the copy is replaced, as tools/refresh.py does)
    (r / DOC).write_text("\n".join(doc_lines[:8] + ["## Renamed heading", ""] + [f"New paragraph {i} that did not exist when the index was built." for i in range(10)] + doc_lines[8:]))
    code2, text2, err2 = run_find(q, r, lambda t: unit(0)); after = hit_lines(text2)
    now_lines = (r / DOC).read_text().split("\n")
    res["T1_revised_page_stale_index"] = {
        "hit_before_revision": before[:1], "hit_after_revision_without_rebuild": after[:1],
        "same_range_returned": bool(before and after and before[0].split(" · ")[0] == after[0].split(" · ")[0]),
        "text_under_range_then": then_text[:200], "text_under_range_now": "\n".join(now_lines[a - 1:b])[:200],
        "text_changed_under_returned_range": then_text != "\n".join(now_lines[a - 1:b]),
        "any_staleness_warning_in_output": any(w in (text2 + err2).lower() for w in ("stale", "sha", "changed since", "rebuild")),
        "index_row_sha_equals_file_sha_now": False}
    # withdrawal: the copy is deleted on the primary; the replica is not told
    (r / DOC).unlink()
    c3, t3, e3 = run_find(q, r, lambda t: unit(0)); c4, t4, e4 = run_find(q, replica, lambda t: unit(0))
    res["T2_withdrawal"] = {"primary_after_delete_hits": hit_lines(t3)[:1], "primary_exit": c3,
        "offline_replica_hits": hit_lines(t4)[:1], "replica_exit": c4,
        "replica_has_release_id_or_expiry_to_refuse_on": False,
        "vector_db_meta_keys": [k for (k,) in sqlite3.connect(str(db)).execute("select key from meta")],
        "note": "withdrawal on the primary reaches a replica only by copying; find.py reads no release identity, age or revocation list"}
    # ---------- T3: partial embedding failure, live index, retry ----------
    r3 = tmp / "build"; (r3 / "docs/gen").mkdir(parents=True)
    def doc(i, extra=""):
        return f"---\ntitle: Gen {i}\ndate: \"2026-01-01\"\n---\n# Gen {i}\n\n" + "\n\n".join(f"Paragraph {j} of document {i} about topic {i % 7}. {extra}" + " filler" * 40 for j in range(6)) + "\n"
    for i in range(60): (r3 / f"docs/gen/a{i:03d}.md").write_text(doc(i))
    calls = {"n": 0, "texts": 0, "fail_at": None}
    class Tok:
        def get(self): return "x"
    def fake_embed(texts, token_provider, url, dim=DIM, task_type="RETRIEVAL_DOCUMENT", dtype="float16"):
        calls["n"] += 1
        if calls["fail_at"] is not None and calls["n"] == calls["fail_at"]: raise RuntimeError("injected: HTTP 503 from the embedding endpoint")
        calls["texts"] += len(texts)
        return [be.pack_vector(unit(int(hashlib.sha1(t.encode()).hexdigest(), 16)), dim=dim, dtype=dtype) for t in texts], sum(len(t) for t in texts) // 4
    be.embed_batch = fake_embed; be.TokenProvider = Tok
    def build(dbp, rr):
        o = io.StringIO()
        try:
            with contextlib.redirect_stdout(o), contextlib.redirect_stderr(o): code = be.main(["--db", str(dbp), "--corpus-root", str(rr), "--roots", "docs", "--workers", "1"])
            return code, None
        except Exception as ex: return None, f"{type(ex).__name__}: {ex}"
    def state(dbp):
        c = sqlite3.connect(str(dbp))
        s = {"files": c.execute("select count(*) from files").fetchone()[0], "chunks": c.execute("select count(*) from chunks").fetchone()[0],
             "dup_ranges": c.execute("select count(*) from (select 1 from chunks group by path,start_line,end_line having count(*)>1)").fetchone()[0],
             "rows": sorted(c.execute("select path,start_line,end_line,sha256 from chunks").fetchall())}
        c.close(); return s
    live = tmp / "live.sqlite"
    calls.update(n=0, texts=0, fail_at=None); code, ex = build(live, r3); s0 = state(live); texts_release_n = calls["texts"]
    # the refresh: one page revised, one withdrawn, 250 new pages (two waves of 200 files)
    (r3 / "docs/gen/a005.md").write_text(doc(5, "REVISED"))
    (r3 / "docs/gen/a010.md").unlink()
    for i in range(250): (r3 / f"docs/gen/b{i:03d}.md").write_text(doc(1000 + i))
    clean = tmp / "clean.sqlite"; calls.update(n=0, texts=0, fail_at=None); build(clean, r3); s_clean = state(clean); texts_clean_full = calls["texts"]
    # how many embed calls does the first wave of the incremental run make? fail in the second wave
    probe = tmp / "probe.sqlite"; shutil.copy(live, probe); calls.update(n=0, texts=0, fail_at=None); build(probe, r3); incr_calls, incr_texts = calls["n"], calls["texts"]
    calls.update(n=0, texts=0, fail_at=incr_calls - 2); code, ex = build(live, r3); s1 = state(live); texts_failed_run = calls["texts"]
    old_sha_a005 = [x for x in s0["rows"] if x[0].endswith("a005.md")][0][3]
    mixed = {"exception": ex, "files": s1["files"], "chunks": s1["chunks"],
             "withdrawn_page_chunks_left": sum(1 for x in s1["rows"] if x[0].endswith("a010.md")),
             "revised_page_served_with_old_sha": any(x[0].endswith("a005.md") and x[3] == old_sha_a005 for x in s1["rows"]),
             "new_pages_indexed": len({x[0] for x in s1["rows"] if "/b" in x[0]}), "new_pages_total": 250,
             "equals_previous_release": s1["rows"] == s0["rows"], "equals_target_release": s1["rows"] == s_clean["rows"]}
    calls.update(n=0, texts=0, fail_at=None); code, ex = build(live, r3); s2 = state(live); texts_retry = calls["texts"]
    res["T3_partial_failure_and_retry"] = {
        "release_n": {"files": s0["files"], "chunks": s0["chunks"]}, "target": {"files": s_clean["files"], "chunks": s_clean["chunks"]},
        "incremental_run_texts_needed": incr_texts,
        "after_failed_run_the_live_index_is": mixed,
        "after_retry": {"exit": code, "equals_target_release": s2["rows"] == s_clean["rows"], "duplicate_ranges": s2["dup_ranges"]},
        "texts_embedded_failed_run_plus_retry": texts_failed_run + texts_retry,
        "texts_paid_twice": texts_failed_run + texts_retry - incr_texts,
        "note": "build_embeddings.py writes the serving file in place: deletions commit first, then each wave of 200 files; a failure leaves a state that is neither the previous nor the target release, and no manifest names it"}
    # ---------- T4: the publisher moves a page to a new URL ----------
    common = load("refresh_common", root / "tools/refresh/common.py")
    sys.path.insert(0, str(root / "tools/refresh")); sys.path.insert(0, str(root / "tools"))
    src = common.load("palantir_docs")
    r4 = tmp / "repo4"; (r4 / "palantir/index").mkdir(parents=True); cache = tmp / "cache4"; (cache / src.NAME).mkdir(parents=True)
    A = src.BASE + "/foundry/ontology/old-name/"; B = src.BASE + "/foundry/ontology/new-name/"
    pA = "palantir/docs/foundry/ontology/old-name.md"
    (r4 / "palantir/index/manifest.jsonl").write_text(json.dumps({"path": pA, "sha256": "0" * 64, "class": "documentation", "source": A, "copied": "2026-11-20", "title": "Old name", "former": []}) + "\n")
    (r4 / "palantir/index/pages.jsonl").write_text(json.dumps({"url": A, "section": "foundry/ontology", "title": "Old name", "path": pA}) + "\n")
    (cache / src.NAME / "discovered.jsonl").write_text(json.dumps({"url": B, "kind": "foundry", "section": "foundry/ontology", "title": "New name"}) + "\n")
    (cache / src.NAME / "listing.json").write_text(json.dumps({"complete": True}))
    ctx = common.Ctx(src, r4, cache, dry_run=True, out=lambda line: None)
    plan = common.diff(ctx)
    res["T4_url_move"] = {"plan": [{"url": e["url"].replace(src.BASE, ""), "state": e["state"], "path": e["path"]} for e in plan],
        "reading": "identity is the URL: the moved page is 'new' (a second SourceItem and path) and the old URL is 'removed' (specs/refresh.md R13: reported, its copy kept, a reviewer decides); nothing links the two, and the old copy stays searchable as documentation"}
finally:
    shutil.rmtree(tmp, ignore_errors=True)
pathlib.Path(out).write_text(json.dumps(res, indent=1, ensure_ascii=False) + "\n"); print(json.dumps(res, indent=1, ensure_ascii=False))
