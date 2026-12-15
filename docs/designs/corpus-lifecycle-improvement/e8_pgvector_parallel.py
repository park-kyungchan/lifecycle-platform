"""E8: parallel-path rehearsal of the derived index on PostgreSQL + pgvector (local disposable container,
loopback only; no cloud, no spend). Loads the installed SQLite index read-only into halfvec(768), then:
identity/count reconciliation, exact top-10 parity with the SQLite backend of tools/find.py, HNSW recall and
latency, filtered search, withdrawal + role enforcement by row-level security, release switch and rollback.
Queries are stored chunk vectors (no query embedding is bought).
Usage: python3 -I -B e8_pgvector_parallel.py <corpus_root> <vector_db> <container> <out.json>
"""
import importlib.util, struct, json, pathlib, random, sqlite3, subprocess, sys, time
root = pathlib.Path(sys.argv[1]); vdb = sys.argv[2]; CT = sys.argv[3]; out = sys.argv[4]
def psql(sql, inp=None, user="postgres", timing=False):
    cmd = ["docker", "exec", "-i", CT, "psql", "-U", user, "-d", "postgres", "-v", "ON_ERROR_STOP=1", "-At", "-F", "\t", "-q"]
    t = time.time(); p = subprocess.run(cmd + ["-c", sql] if inp is None else cmd + ["-c", sql], input=inp, capture_output=True)
    if p.returncode != 0: raise RuntimeError(p.stderr.decode()[:500])
    return p.stdout.decode().strip(), round((time.time() - t) * 1000)
res = {}
con = sqlite3.connect(f"file:{vdb}?mode=ro", uri=True)
psql("""drop table if exists chunk cascade; drop table if exists item cascade; drop table if exists release cascade; drop table if exists serving cascade;
create table item (path text primary key, root text not null, source_class text not null, sha256 text not null, status text not null default 'active');
create table release (release_id text primary key, corpus_commit text not null, recipe text not null, status text not null);
create table chunk (release_id text not null references release, path text not null references item, start_line int not null, end_line int not null, sha256 text not null, source_class text not null, embedding halfvec(768) not null, primary key (release_id, path, start_line, end_line));
create table serving (one boolean primary key default true check (one), release_id text not null references release);""")
psql("insert into release values ('rel-20261208','unknown (index meta holds no corpus commit)','chunk-v1/meta-prefix-v1/gemini-embedding-001-768-f16','published'); insert into serving(release_id) values ('rel-20261208')")
t0 = time.time()
rows = con.execute("select path, root, sha256 from files").fetchall()
cls = dict(con.execute("select path, min(source_class) from chunks group by path"))
psql("copy item(path,root,source_class,sha256) from stdin", "".join(f"{p}\t{r}\t{cls.get(p,'')}\t{s}\n" for p, r, s in rows).encode())
n = 0; buf = []; ids = []
def flush():
    global buf
    if buf: psql("copy chunk(release_id,path,start_line,end_line,sha256,source_class,embedding) from stdin", "".join(buf).encode()); buf = []
for cid, path, a, b, sha, sc, blob in con.execute("select id,path,start_line,end_line,sha256,source_class,embedding from chunks"):
    v = struct.unpack("768e", blob)
    buf.append(f"rel-20261208\t{path}\t{a}\t{b}\t{sha}\t{sc}\t[{','.join(repr(x) for x in v)}]\n"); n += 1
    if len(buf) >= 4000: flush()
flush(); load_s = time.time() - t0
res["load"] = {"chunks_sqlite": n, "chunks_pg": int(psql("select count(*) from chunk")[0]), "items_pg": int(psql("select count(*) from item")[0]), "seconds": round(load_s, 1),
               "table_bytes": int(psql("select pg_total_relation_size('chunk')")[0]), "sqlite_bytes": pathlib.Path(vdb).stat().st_size}
# reconciliation of identity: (path,start,end,sha) sets equal
a_set = {(p, a, b, s) for p, a, b, s in con.execute("select path,start_line,end_line,sha256 from chunks")}
b_txt, _ = psql("select path,start_line,end_line,sha256 from chunk")
b_set = {(x[0], int(x[1]), int(x[2]), x[3]) for x in (l.split("\t") for l in b_txt.split("\n"))}
res["reconcile"] = {"only_sqlite": len(a_set - b_set), "only_pg": len(b_set - a_set)}
# exact parity with the SQLite backend find.py uses
s = importlib.util.spec_from_file_location("find", root / "tools/find.py"); find = importlib.util.module_from_spec(s); s.loader.exec_module(find)
backend = find.get_vector_backend(backend="sqlite", vector_db=vdb)
random.seed(20261212); sample = random.sample(sorted(a_set), 60)
def vec_of(p, a, b):
    blob = con.execute("select embedding from chunks where path=? and start_line=? and end_line=?", (p, a, b)).fetchone()[0]; return list(struct.unpack("768e", blob))
def lit(v): return "[" + ",".join(repr(x) for x in v) + "]"
def pg_top(v, k=10, pre="", where="true"):
    o, ms = psql(f"{pre} select path,start_line,end_line from chunk where release_id=(select release_id from serving) and {where} order by embedding <=> '{lit(v)}'::halfvec(768) limit {k}")
    return [tuple([x[0], int(x[1]), int(x[2])]) for x in (l.split("\t") for l in o.split("\n") if l)], ms
EXACT = "set enable_indexscan=off; set enable_bitmapscan=off;"
same10 = overlap = 0; sq_ms = []; pg_exact_ms = []
for (p, a, b, _) in sample[:25]:
    v = vec_of(p, a, b); t = time.time(); sq = backend.search(v, "all", top_k=10); sq_ms.append((time.time() - t) * 1000)
    sq_ids = [(r["path"], r["start_line"], r["end_line"]) for _, r in sq]
    pg_ids, ms = pg_top(v, 10, EXACT); pg_exact_ms.append(ms)
    same10 += 1 if sq_ids == pg_ids else 0; overlap += len(set(sq_ids) & set(pg_ids))
res["exact_parity_sqlite_vs_pg"] = {"queries": 25, "identical_ordered_top10": same10, "mean_set_overlap_of_10": round(overlap / 25, 2),
    "sqlite_scan_ms_median": round(sorted(sq_ms)[12]), "pg_exact_scan_ms_median_incl_docker_exec": sorted(pg_exact_ms)[12]}
# HNSW
_, ms = psql("set max_parallel_maintenance_workers=0; set maintenance_work_mem='512MB'; create index chunk_hnsw on chunk using hnsw (embedding halfvec_cosine_ops)"); 
res["hnsw"] = {"build_ms": ms, "index_bytes": int(psql("select pg_relation_size('chunk_hnsw')")[0])}
def recall(pre, where="true", qs=sample):
    hit = tot = 0; times = []
    for (p, a, b, _) in qs:
        v = vec_of(p, a, b); ex, _ = pg_top(v, 10, EXACT, where); ap, ms = pg_top(v, 10, pre, where); times.append(ms)
        hit += len(set(ex) & set(ap)); tot += len(ex)
    return {"recall_at_10": round(hit / max(tot, 1), 3), "returned_fraction": None, "ms_median_incl_docker_exec": sorted(times)[len(times) // 2]}
res["hnsw"]["default_ef40"] = recall("set hnsw.ef_search=40;")
res["hnsw"]["ef200"] = recall("set hnsw.ef_search=200;")
tr = "source_class in ('talk transcript','transcript')"; doc = "source_class in ('documentation')"
res["hnsw"]["filter_documentation_only_ef40"] = recall("set hnsw.ef_search=40;", doc)
res["hnsw"]["filter_talk_transcript_only_ef40 (2% of rows)"] = recall("set hnsw.ef_search=40;", "source_class='talk transcript'")
res["hnsw"]["filter_talk_transcript_only_ef40_iterative_scan"] = recall("set hnsw.ef_search=40; set hnsw.iterative_scan=relaxed_order;", "source_class='talk transcript'")
o, _ = psql("explain (analyze, timing on, format json) select path from chunk order by embedding <=> (select embedding from chunk limit 1) limit 10")
try: res["hnsw"]["server_side_execution_ms"] = json.loads(o)[0]["Execution Time"]
except Exception: res["hnsw"]["server_side_execution_ms"] = None
# security: a retrieval role that can only read what the published release serves of active items
psql("""drop role if exists retrieval_agent; create role retrieval_agent login password 'x-not-used'; 
alter table chunk enable row level security; alter table item enable row level security;
create policy served_chunks on chunk for select to retrieval_agent using (release_id = (select release_id from serving) and exists (select 1 from item i where i.path = chunk.path and i.status = 'active'));
create policy active_items on item for select to retrieval_agent using (status = 'active');
grant select on chunk, item, serving to retrieval_agent;""")
victim = sample[0][0]
def as_agent(sql): return psql(f"set role retrieval_agent; {sql}")[0]
before = int(as_agent(f"select count(*) from chunk where path = '{victim}'"))
psql(f"update item set status='withdrawn' where path = '{victim}'")
v = vec_of(*sample[0][:3])
after = int(as_agent(f"select count(*) from chunk where path = '{victim}'"))
knn_paths = as_agent(f"select path from chunk order by embedding <=> '{lit(v)}'::halfvec(768) limit 10").split("\n")
deny = {}
for name, sql in (("update", f"update item set status='active' where path='{victim}'"), ("delete", "delete from chunk"), ("insert_release", "insert into release values ('x','x','x','published')"), ("switch_release", "update serving set release_id='x'")):
    try: as_agent(sql); deny[name] = "ALLOWED"
    except RuntimeError as ex: deny[name] = "refused: " + str(ex).strip().split("\n")[0][:90]
res["withdrawal_and_role"] = {"withdrawn_path": victim, "agent_rows_before": before, "agent_rows_after_withdraw": after, "withdrawn_path_in_agent_knn_top10": victim in knn_paths,
    "owner_rows_still_present_for_audit": int(psql(f"select count(*) from chunk where path = '{victim}'")[0]), "agent_writes": deny}
psql(f"update item set status='active' where path = '{victim}'")
res["withdrawal_and_role"]["agent_rows_after_restore"] = int(as_agent(f"select count(*) from chunk where path = '{victim}'"))
# release switch + rollback: a candidate release with one path re-chunked, published atomically, then rolled back
psql(f"""insert into release values ('rel-candidate','c2','chunk-v2','candidate');
insert into chunk select 'rel-candidate', path, start_line, end_line, sha256, source_class, embedding from chunk where release_id='rel-20261208' and path <> '{victim}';""")
c_old = int(as_agent("select count(*) from chunk"))
psql("begin; update release set status='superseded' where release_id='rel-20261208'; update release set status='published' where release_id='rel-candidate'; update serving set release_id='rel-candidate'; commit;")
c_new = int(as_agent("select count(*) from chunk"))
psql("begin; update release set status='rolled_back' where release_id='rel-candidate'; update release set status='published' where release_id='rel-20261208'; update serving set release_id='rel-20261208'; commit;")
c_back = int(as_agent("select count(*) from chunk"))
res["release_switch"] = {"served_rows_release_n": c_old, "after_publish_candidate": c_new, "after_rollback": c_back, "rollback_restores_exactly": c_back == c_old,
    "two_releases_stored_side_by_side_bytes": int(psql("select pg_total_relation_size('chunk')")[0])}
res["pg"] = {"version": psql("select version()")[0][:40], "pgvector": psql("select extversion from pg_extension where extname='vector'")[0]}
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n"); print(json.dumps(res, indent=1))
