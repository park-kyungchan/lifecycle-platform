# Runbook: ap-pg, the host's PostgreSQL 17 with pgvector

`deploy/ap-pg.service` runs one container named `ap-pg` from `pgvector/pgvector` pinned by digest
(`sha256:5b07d56d9dff59b4dcfa6bb385f1870c9c4a2f30389bab4444e8d361e0739061`, PostgreSQL 17 with pgvector):
data in `/var/lib/agent-platform/pg/data`, port 5432 published on `127.0.0.1` only, `--memory 1536m --memory-swap 1536m`
(1.5 GiB, no swap beyond it), `--oom-score-adj -500`, `--cpus 1`, `shared_buffers=384MB`, `maintenance_work_mem=256MB`. `deploy/ap-pg-dump.timer` starts
`deploy/ap-pg-dump.service` daily at 03:40 UTC. `scripts/ap-pg` (Python 3, standard library, the docker CLI) is the
one tool of the service; each verb prints one JSON line on stdout and exits 0 done, 1 failed, 2 usage.

| Verb | What it does |
| --- | --- |
| `prepare` | (`ExecStartPre`) makes `AP_PG_DIR` (default `/var/lib/agent-platform/pg`, mode 0700) with `data/`, `dumps/` and `secrets.json` (0600, root): generated passwords of `postgres`, `corpus_writer` and `corpus_reader`, written once and never rewritten (an invalid file fails the verb and stays as it is). Writes a fresh throwaway bootstrap password to `/run/ap-pg/bootstrap-password` (systemd's `RuntimeDirectory`, 0700) for the image's first `initdb`. |
| `roles` | (`ExecStartPost`) waits until the server answers on TCP inside the container (`AP_PG_WAIT`, default 480 seconds), then over `docker exec -i ap-pg psql` with SQL on stdin: creates or updates the login roles `corpus_writer` and `corpus_reader` and sets the `postgres` password, all from `secrets.json` as SCRAM-SHA-256 verifiers computed by the script (no password reaches the server, its log or the journal); creates the database `corpus` when absent; in it, `CREATE EXTENSION IF NOT EXISTS vector`, `corpus_writer` usage and create on `public` and DML on its tables, `corpus_reader` `SELECT` on `public`'s tables now and, by default privileges of `postgres` and `corpus_writer`, later. Removes the bootstrap file. Idempotent. |
| `probe` | `{"ok","version","vector","listen","memory"}`: `ok` only when `SELECT 1` answers, extension `vector` is available and `docker port ap-pg 5432/tcp` is `127.0.0.1:5432` alone; `memory` holds `{"current_bytes","anon_bytes","file_bytes","shmem_bytes","limit_bytes"}` read from the container's cgroup v2 `memory.current`, `memory.stat` (`anon`/`file`/`shmem`) and `memory.max` (`"max"` as `null`) under `AP_PG_CGROUP_ROOT` (default `/sys/fs/cgroup`, checking `system.slice/docker-<id>.scope` then `docker/<id>`), or `null` when the container id or cgroup directory is absent. The deliver health gate of lifecycle-platform runs it beside its other probes (`crates/ap/src/deliver_apollo.rs`). |
| `dump` | one `pg_dump -Fc` per database (every connectable non-template database: `corpus`, `postgres`) as members `<database>.dump` of one tar file `dumps/ap-pg-<UTC stamp>.dump` (0600); keeps the newest 3. |
| `undo [--remove-data --confirm]` | `systemctl disable --now ap-pg-dump.timer`, `stop ap-pg-dump.service`, `disable --now ap-pg.service` (named by `AP_PG_CONTAINER`), reads back that none is active or enabled, `docker rm --force ap-pg`; keeps `AP_PG_DIR` unless both flags are given. |

`AP_PG_CONTAINER` (default `ap-pg`), `AP_PG_DIR` and `AP_PG_CGROUP_ROOT` (default `/sys/fs/cgroup`) name another container, directory and cgroup root, for tests and scratch runs.

## Secrets

`/var/lib/agent-platform/pg/secrets.json` is the only file that holds the passwords. They are never in Git, argv,
stdout, stderr, the journal, a record or a page: `roles` sends verifiers on psql's stdin, and the container's only
password input is the bootstrap file, whose value is a throwaway the first `initdb` gives `postgres` until `roles`
replaces it. Release imports run as the container's `postgres` over `docker exec` (local socket, no password); the two
login roles are for later TCP clients on `127.0.0.1:5432`, which read their password from the file as root:

```sh
python3 -c 'import json; print(json.load(open("/var/lib/agent-platform/pg/secrets.json"))["corpus_reader"])'   # never into a record or a page
```

## Install and read back

`ap deliver` installs the three unit files after merge (`specs/ap/deliver.md` R48 to R50): it enables and starts
`ap-pg.service` (an `[Install]` service the host had no entry of) and `ap-pg-dump.timer`. Then:

```sh
systemctl is-active ap-pg.service                                   # active
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg probe   # {"ok":true,...,"listen":["127.0.0.1:5432"]}
ss -ltn | grep ':5432 '                                             # 127.0.0.1:5432 alone
systemctl is-enabled ap-pg-dump.timer                               # enabled
stat -c '%a %U %n' /var/lib/agent-platform/pg /var/lib/agent-platform/pg/secrets.json   # 700 root, 600 root
```

The first start pulls the image by digest when the host does not hold it (`TimeoutStartSec=600`).

## The first use: the served corpus release

With lifecycle-corpus's own tool, as the container's `postgres` into the database `corpus`:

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
docker exec -i ap-pg pg_restore -U postgres -d corpus --clean --if-exists < "$W/corpus.dump"
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg roles   # grants and default privileges again
rm -rf -- "$W"
```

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
