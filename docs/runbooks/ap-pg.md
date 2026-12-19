# Runbook: ap-pg, the host's PostgreSQL 17 with pgvector

`deploy/ap-pg.service` runs one container named `ap-pg` from `pgvector/pgvector` pinned by digest
(`sha256:5b07d56d9dff59b4dcfa6bb385f1870c9c4a2f30389bab4444e8d361e0739061`, PostgreSQL 17 with pgvector):
data in `/var/lib/agent-platform/pg/data`, port 5432 published on `127.0.0.1` only, `--memory 1536m --memory-swap 1536m`
(1.5 GiB, no swap beyond it), `--oom-score-adj -500`, `--cpus 1`, `shared_buffers=384MB`, `maintenance_work_mem=256MB`. `deploy/ap-pg-dump.timer` starts
`deploy/ap-pg-dump.service` daily at 03:40 UTC. `scripts/ap-pg` (Python 3, standard library, the docker CLI) is the
one tool of the service; each verb prints one JSON line on stdout and exits 0 done, 1 failed, 2 usage.

| Verb | What it does |
| --- | --- |
| `prepare` | (`ExecStartPre`) makes `AP_PG_DIR` (default `/var/lib/agent-platform/pg`, mode 0700) with `data/`, `dumps/` and `secrets.json` (0600, root): generated passwords of `postgres`, `corpus_writer` and `corpus_reader`, written once and never rewritten (an invalid file fails the verb and stays as it is). Writes a fresh throwaway bootstrap password to `/run/ap-pg/bootstrap-password` (systemd's `RuntimeDirectory`, 0700) for the image's first `initdb`, and makes `/run/ap-pg/socket` (0700, owner postgres), mounted as the container's `/var/run/postgresql`. |
| `roles` | (`ExecStartPost`) waits until the server answers on TCP inside the container (`AP_PG_WAIT`, default 480 seconds), then over `docker exec -i --user postgres ap-pg psql` (peer) with SQL on stdin: creates or updates the login roles `corpus_writer` and `corpus_reader` and sets the `postgres` password, all from `secrets.json` as SCRAM-SHA-256 verifiers computed by the script (no password reaches the server, its log or the journal); creates the database `corpus` when absent; in it, `CREATE EXTENSION IF NOT EXISTS vector`, `corpus_writer` usage and create on `public` and DML on its tables, `corpus_reader` `SELECT` on `public`'s tables now and, by default privileges of `postgres` and `corpus_writer`, later; creates or updates `ont_engine` (section "The engine's socket"). Then writes `pg_hba.conf` and `pg_ident.conf` in the data directory (keeping the first `pg_hba.conf` it replaces as `pg_hba.conf.before-<UTC stamp>`), runs `SELECT pg_reload_conf()` and reads back `pg_hba_file_rules` and `pg_ident_file_mappings`: an error row, a `trust` row, other than 3 rules or other than the one mapping fails the verb with `hba_unreadable`. Removes the bootstrap file. Idempotent. |
| `probe` | `{"ok","version","vector","listen","memory","socket"}`: `ok` only when `SELECT 1` answers, extension `vector` is available and `docker port ap-pg 5432/tcp` is `127.0.0.1:5432` alone; `memory` holds `{"current_bytes","anon_bytes","file_bytes","shmem_bytes","limit_bytes"}` read from the container's cgroup v2 `memory.current`, `memory.stat` (`anon`/`file`/`shmem`) and `memory.max` (`"max"` as `null`) under `AP_PG_CGROUP_ROOT` (default `/sys/fs/cgroup`, checking `system.slice/docker-<id>.scope` then `docker/<id>`), or `null` when the container id or cgroup directory is absent; `socket` is true when `SELECT 1` answers as `ont_engine` in the database `corpus` through `/run/ap-pg/socket/.s.PGSQL.5432` without a password, and does not enter `ok`. The deliver health gate of lifecycle-platform runs it beside its other probes (`crates/ap/src/deliver_apollo.rs`). |
| `dump` | as the container's `postgres` (`docker exec --user postgres`, peer), one `pg_dump -Fc` per database (every connectable non-template database: `corpus`, `postgres`) as members `<database>.dump` of one tar file `dumps/ap-pg-<UTC stamp>.dump` (0600); keeps the newest 3; refuses with `low_disk` when free space on `dumps/` is below 10 GiB. |
| `dump-hot` | as the container's `postgres`, one `pg_dump -Fc -N public` per non-scratch database (`rehearse_*` skipped) as members `<database>.dump` of `dumps/ap-pg-hot-<UTC stamp>.dump` (0600); excludes immutable `public` vector tables (~1.65 MiB vs ~551 MiB full dump); tiered retention: newest 8 dumps, newest 1 per UTC hour (24h), newest 1 per UTC day (3d); refuses with `low_disk` when free space on `dumps/` is below 10 GiB. |
| `scratch-create <name>` | `CREATE DATABASE "<name>" OWNER ont_engine` over `docker exec -i --user postgres ap-pg psql` (peer) on the database `postgres`, for a rehearsal on a scratch copy; a name that is not `rehearse_` then 1 to 54 of `[a-z0-9_]` is `name_refused` (exit 2) before any call, so no other database is ever created. |
| `scratch-drop <name>` | `DROP DATABASE IF EXISTS "<name>" WITH (FORCE)` the same way, the same names only (`name_refused` otherwise): `corpus`, `postgres` and every database not named `rehearse_*` are out of its reach. |
| `undo [--remove-data --confirm]` | `systemctl disable --now ap-pg-dump-hot.timer`, `stop ap-pg-dump-hot.service`, `disable --now ap-pg-dump.timer`, `stop ap-pg-dump.service`, `disable --now ap-pg.service` (5 units, named by `AP_PG_CONTAINER`), reads back that none is active or enabled, `docker rm --force ap-pg`; keeps `AP_PG_DIR` unless both flags are given. |

`AP_PG_CONTAINER` (default `ap-pg`), `AP_PG_DIR` and `AP_PG_CGROUP_ROOT` (default `/sys/fs/cgroup`) name another container, directory and cgroup root, for tests and scratch runs.

## Secrets

`/var/lib/agent-platform/pg/secrets.json` is the only file that holds the passwords. They are never in Git, argv,
stdout, stderr, the journal, a record or a page: `roles` sends verifiers on psql's stdin, and the container's only
password input is the bootstrap file, whose value is a throwaway the first `initdb` gives `postgres` until `roles`
replaces it. Release imports run as the container's `postgres` over `docker exec --user postgres` (local socket, peer,
no password); the engine logs in as `ont_engine` on the host's socket without one; the two login roles are for TCP
clients on `127.0.0.1:5432`, which read their password from the file as root:

```sh
python3 -c 'import json; print(json.load(open("/var/lib/agent-platform/pg/secrets.json"))["corpus_reader"])'   # never into a record or a page
```

## The engine's socket

The server's Unix socket is `/run/ap-pg/socket/.s.PGSQL.5432` on the host (`--volume /run/ap-pg/socket:/var/run/postgresql`;
`/run/ap-pg` is 0700 root, so only root reaches it). `roles` writes `/var/lib/agent-platform/pg/data/pg_hba.conf`
(0600, owner postgres) as exactly

```
local all postgres peer
local all ont_engine peer map=ont
host all all all scram-sha-256
```

and `pg_ident.conf` (0600, owner postgres) as

```
ont root ont_engine
```

each by a new file renamed over the old one. Over the socket, `postgres` is admitted as the container's OS user
`postgres` and `ont_engine` as the OS user `root` through the map `ont` (the host's root, the engine, connecting on the
mounted socket; inside the container, `docker exec` as root); every other local login is refused. TCP, published on
`127.0.0.1:5432` alone, asks SCRAM-SHA-256 of every role. No line admits without a password check. A `docker exec` of
`psql`, `pg_dump` or `pg_restore` as `postgres` therefore needs `--user postgres`.

`ont_engine` has `LOGIN`, no password, `NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS`, `CONNECT` and
`CREATE` on the database `corpus` (its schema per domain), and `USAGE` and `SELECT` on the schema `corpus`'s tables when
that schema exists. The engine's tool connects with the socket directory as host:

```sh
ont-pg-corpus bench-reads --sqlite-dir <dir> --host /run/ap-pg/socket --user ont_engine   # no --secrets-json for its own login
```

Read back:

```sh
docker exec --user postgres ap-pg psql -U postgres -At -c "SELECT line_number, type, user_name, auth_method, options, error FROM pg_hba_file_rules"
docker exec --user postgres ap-pg psql -U postgres -At -c "SELECT count(*) FROM pg_hba_file_rules WHERE auth_method = 'trust'"   # 0
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg probe   # "socket":true
```

Undo of the socket's login, with the server running: put back the file `roles` kept, then reload. It holds until the
next start of `ap-pg.service`, whose `roles` writes the three lines again; to keep it, revert this change's
`scripts/ap-pg` first. (The kept file is the image's own, whose local lines admit without a password check.)

```sh
B=$(ls /var/lib/agent-platform/pg/data/pg_hba.conf.before-* | LC_ALL=C sort | head -n 1)
cp -p -- "$B" /var/lib/agent-platform/pg/data/pg_hba.conf
docker exec --user postgres ap-pg psql -U postgres -c 'SELECT pg_reload_conf()'
docker exec --user postgres ap-pg psql -U postgres -c 'DROP ROLE ont_engine'   # optional; after its objects are gone
```

`pg_ident.conf`'s map `ont` stays and admits nobody once no `pg_hba.conf` line names it.

## Install and read back

`ap deliver` installs the three unit files after merge (`specs/ap/deliver.md` R48 to R50): it enables and starts
`ap-pg.service` (an `[Install]` service the host had no entry of) and `ap-pg-dump.timer`. Then:

```sh
systemctl is-active ap-pg.service                                   # active
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg probe   # {"ok":true,...,"listen":["127.0.0.1:5432"],...,"socket":true}
ss -ltn | grep ':5432 '                                             # 127.0.0.1:5432 alone
systemctl is-enabled ap-pg-dump.timer                               # enabled
stat -c '%a %U %n' /var/lib/agent-platform/pg /var/lib/agent-platform/pg/secrets.json   # 700 root, 600 root
```

The first start pulls the image by digest when the host does not hold it (`TimeoutStartSec=600`).

## The first use: the served corpus release

With lifecycle-corpus's own tool, as the container's `postgres` into the database `corpus` (its `docker exec` must run
as the container's OS user `postgres`, which peer admits; as root it is refused):

```sh
/usr/bin/time -v python3 tools/release_pg.py --container ap-pg import <served release>      # seconds, max RSS of the client
python3 tools/release_pg.py --container ap-pg reconcile <served release>                    # counts, identity, top-10
docker stats --no-stream ap-pg                                                              # container memory now
cat /sys/fs/cgroup/system.slice/docker-$(docker inspect -f '{{.Id}}' ap-pg).scope/memory.peak    # its peak (cgroup v2, systemd driver)
du -sb /var/lib/agent-platform/pg/data                                                      # data directory size
```

Record the seconds, the container's peak memory and the data directory's size with the reconcile answer.

## Restore a dump

```sh
F=$(ls /var/lib/agent-platform/pg/dumps/ap-pg-*.dump | LC_ALL=C sort | tail -n 1)
W=$(mktemp -d) && tar -xf "$F" -C "$W" && ls "$W"                  # corpus.dump postgres.dump
docker exec -i --user postgres ap-pg pg_restore -U postgres -d corpus --clean --if-exists < "$W/corpus.dump"
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg roles   # grants and default privileges again
rm -rf -- "$W"
```

## Scratch databases: the rehearsal of the work store

`scripts/ap-store-rehearse` (deploy/README.md, section "The work store's rehearsal") creates `rehearse_<UTC stamp>` and
`rehearse_<stamp>_restore` with `scratch-create`, owned by `ont_engine`, which reaches them on the socket without a
password, and drops both with `scratch-drop` at its end, also on failure. By hand:

```sh
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg scratch-create rehearse_manual   # {"ok":true,"verb":"scratch-create","database":"rehearse_manual","owner":"ont_engine"}
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg scratch-drop rehearse_manual     # {"ok":true,"verb":"scratch-drop","database":"rehearse_manual"}
docker exec --user postgres ap-pg psql -U postgres -At -c "SELECT datname FROM pg_database WHERE datname LIKE 'rehearse%'"   # none after a rehearsal
```

A rehearsal that was killed (SIGKILL) leaves its databases: drop each name the last query lists with `scratch-drop`.

## Store consumers and cutover status (`pgm-store-consumers-pg`)

| Consumer | Status | Behavior with `backend.json` on `postgresql` |
| --- | --- | --- |
| `scripts/ap-storage-check` | PG-aware | Reads `<store_dir>/backend.json` (same R36–R37 contract as `engine/crates/ont/src/backend.rs`). PG domains are queried over the marker's Unix socket (peer auth, no password) for `pg_database_size`, schema bytes (`pg_total_relation_size` over `relkind IN ('r','m')`), `heads`/`active_heads`/`history`/`action_log` counts, and `idx_ont_%` index count; frozen `*.sqlite` files whose domain is in the marker are skipped. Without a marker, SQLite behavior is unchanged. Vector telemetry defaults to the served corpus release (`<CORPUS_RELEASES>/current.json` -> `<release_id>/index.sqlite`), returning explicit `present: false` and `reason` if absent (never falling back to stale `corpus-vectors.sqlite`). |
| `scripts/ap-store-archive` | Fail-closed | Reads `<store_parent>/backend.json`. Refuses with exit 2 (`pg_backend_uses_pg_dump`) when the target domain is on PG (or `backend_marker_invalid` / `store_path_is_symlink` on invalid markers) before opening the store or running SQLite archive/prune/VACUUM. `--read` still serves historical SQLite archives. Disable `ap-store-archive.timer` once `work` cuts over to PG. |
| `deploy/ap-pg-dump.timer` | Daily full (`03:40:00 UTC`) | Runs `scripts/ap-pg dump` daily at `03:40:00 UTC` with `KEEP = 3` (~1.65 GiB total, including `public.corpus_chunks`). |
| `deploy/ap-pg-dump-hot.timer` | Every 15m (`*:00,15,30,45:00 UTC`) | Runs `scripts/ap-pg dump-hot` (`pg_dump -Fc -N public`, excluding `rehearse_*`) with tiered retention (`8` recent, `24` hourly, `3` daily) and a 10 GiB free-space floor. Hot dumps exclude `public`, so Ontology schemas must not reference non-extension objects in `public`. |
| `scripts/ap-pg` | Split full + hot | `dump` keeps flat `KEEP = 3` for full backups; `dump-hot` keeps tiered `8/24/3` for hot (`-N public`) backups. Both refuse with `low_disk` when free space on `dumps/` is below 10 GiB. |
| `scripts/backup-store.sh` | Follow-up (PR #828) | Not edited in `pgm-store-consumers-pg`; make PG-aware after PR #828 merges. |
| `scripts/restore-drill.sh` | Follow-up | Currently drills encrypted `work-*.sqlite.gpg` backups; add PG dump drill support alongside cutover. |

Hot restore procedure (`ap-pg-hot-*.dump` contains only non-`public` schemas; **do not** run `pg_restore --clean --if-exists` against the live `corpus` database because `pg_dump -Fc -N public` can omit/conflict with `public` objects and `DROP EXTENSION vector` fails):

1. Extract `<db>.dump` from the chosen `dumps/ap-pg-hot-<UTC stamp>.dump` tar archive into a `0700` scratch directory.
2. Restore into a scratch database created with `scripts/ap-pg scratch-create rehearse_restore_<stamp>` (e.g. `pg_restore -U postgres -d rehearse_restore_<stamp> --no-owner --no-privileges <db>.dump`), verify row counts/digests, or restore only the target hot schemas (`--schema=<schema> --clean --if-exists`) after stopping writers.
3. For a full disaster recovery including `public.corpus_chunks` and extensions, restore from the daily `ap-pg-<UTC stamp>.dump` first and replay the newest `ap-pg-hot-*.dump` schema-by-schema.

Verify the served release vector check read-only:

```sh
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-storage-check | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["backend"], d["vectors"])'
```

## Rollback window

- **0–48 h after cutover** (schema kept frozen): export PostgreSQL back to SQLite at one snapshot, verify digests, and remove `/var/lib/ontology-platform/ont/v2/backend.json`.
- **>48 h after cutover**: restore from the latest verified `ap-pg` dump (target `<=15 min` RPO once the 15-minute dump timer and tiered retention are installed).

## Undo

```sh
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg undo                            # keeps the data
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg undo --remove-data --confirm     # removes AP_PG_DIR too
```

The unit files stay in `/etc/systemd/system`; a later `ap deliver` finds them `same` and enables nothing, so the undo
holds until a Lead runs `systemctl enable --now ap-pg.service ap-pg-dump.timer`. A read-back of `undo` on scratch
data: `AP_PG_DIR=$(mktemp -d)/pg scripts/ap-pg prepare` with `RUNTIME_DIRECTORY` also on a scratch directory, then
`AP_PG_DIR=<same> AP_PG_CONTAINER=ap-pg-scratch scripts/ap-pg undo` keeps the directory, and with
`--remove-data --confirm` removes it. `undo` names its units by the container (`<container>.service`,
`<container>-dump.timer`, `<container>-dump.service`), so a scratch container touches none of the host's units.
