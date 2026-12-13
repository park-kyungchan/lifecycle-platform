"""E3: read-only audit of the derived vector index against the installed checkout.
Opens the SQLite file with mode=ro (immutable=0, no writes). Standard library only, no network.
Usage: python3 -I -B e3_vector_index_audit.py <corpus_root> <vector_db> <out.json>
"""
import collections, hashlib, importlib.util, json, pathlib, sqlite3, sys
root = pathlib.Path(sys.argv[1]); db = sys.argv[2]; out = sys.argv[3]
s = importlib.util.spec_from_file_location("be", root / "tools/build_embeddings.py"); be = importlib.util.module_from_spec(s); s.loader.exec_module(be)
con = sqlite3.connect(f"file:{db}?mode=ro", uri=True)
meta = dict(con.execute("select key,value from meta"))
files = {p: (sha, lc, cc, at) for p, sha, lc, cc, at in con.execute("select path,sha256,line_count,chunk_count,indexed_at from files")}
res = {"meta": meta, "meta_keys_missing_for_reproducible_release": [k for k in ("corpus_commit", "chunker_version", "prefix_recipe", "task_type", "build_id", "source_manifest_digest") if k not in meta],
       "files": len(files), "chunks": con.execute("select count(*) from chunks").fetchone()[0]}
res["indexed_at_range"] = [min(v[3] for v in files.values()), max(v[3] for v in files.values())]
res["chunks_by_root"] = dict(con.execute("select root,count(*) from chunks group by root"))
res["chunks_by_class"] = dict(con.execute("select source_class,count(*) from chunks group by source_class"))
# candidates today
cand = {}
for root_name, rel, rec, dates in be.discover_files(root, list(be.VALID_ROOTS)):
    cand[rel] = hashlib.sha256((root / rel).read_bytes()).hexdigest()
res["candidate_files_now"] = len(cand)
res["unindexed"] = sorted(p for p in cand if p not in files)
res["indexed_not_candidate"] = sorted(p for p in files if p not in cand)
res["hash_changed"] = sorted(p for p in files if p in cand and cand[p] != files[p][0])
# roots of the checkout that no index root covers (what an agent can cite but semantic search can never return)
tracked = collections.Counter()
import subprocess
ls = subprocess.run(["git", "-C", str(root), "ls-files"], capture_output=True, text=True).stdout.split("\n")
md = [p for p in ls if p.endswith(".md")]
covered_roots = set(be.VALID_ROOTS)
unc = collections.Counter(p.split("/")[0] for p in md if p.split("/")[0] not in covered_roots and "/" in p)
res["md_files_under_roots_outside_index"] = dict(unc)
# chunk row integrity
bad_range = con.execute("select count(*) from chunks c join files f on f.path=c.path where c.end_line>f.line_count or c.start_line<1 or c.start_line>c.end_line").fetchone()[0]
sha_mismatch = con.execute("select count(*) from chunks c join files f on f.path=c.path where c.sha256<>f.sha256").fetchone()[0]
orphans = con.execute("select count(*) from chunks c left join files f on f.path=c.path where f.path is null").fetchone()[0]
dup_range = con.execute("select count(*) from (select path,start_line,end_line,count(*) n from chunks group by 1,2,3 having n>1)").fetchone()[0]
cc_mismatch = con.execute("select count(*) from files f where chunk_count<>(select count(*) from chunks c where c.path=f.path)").fetchone()[0]
res["integrity"] = {"range_outside_file": bad_range, "chunk_sha_ne_file_sha": sha_mismatch, "orphan_chunks": orphans, "duplicate_path_range": dup_range, "file_chunk_count_mismatch": cc_mismatch}
# duplicate served content: identical embedding blobs under different paths
h = collections.defaultdict(set); n = 0; zero = 0; blen = collections.Counter()
for path, cls, blob in con.execute("select path,source_class,embedding from chunks"):
    blen[len(blob)] += 1
    k = hashlib.sha1(blob).digest(); h[k].add((path, cls)); n += 1
dups = {k: v for k, v in h.items() if len({p for p, _ in v}) > 1}
res["embedding_blob_bytes"] = dict(blen)
res["identical_embedding_groups_across_paths"] = len(dups)
res["chunks_in_identical_groups"] = sum(len(v) for v in dups.values())
cross = [sorted(v) for v in dups.values() if len({c for _, c in v}) > 1]
res["identical_groups_spanning_classes"] = len(cross)
res["identical_group_examples"] = [sorted(v)[:3] for v in list(dups.values())[:5]]
res["identical_cross_class_examples"] = cross[:3]
# chunk-level identity: autoincrement ids only
res["chunk_id_kind"] = "INTEGER AUTOINCREMENT (not derived from content or revision; changes on every rebuild of a file)"
pathlib.Path(out).write_text(json.dumps(res, indent=1) + "\n"); print(json.dumps(res, indent=1))
