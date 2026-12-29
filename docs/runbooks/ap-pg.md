# Runbook: ap-pg, the host's PostgreSQL 17 with pgvector

`deploy/ap-pg.service` runs one container named `ap-pg` from `pgvector/pgvector` pinned by digest
(`sha256:5b07d56d9dff59b4dcfa6bb385f1870c9c4a2f30389bab4444e8d361e0739061`, PostgreSQL 17 with pgvector):
data in `/var/lib/agent-platform/pg/data`, port 5432 published on `127.0.0.1` only, `--memory 1536m --memory-swap 1536m`
(1.5 GiB, no swap beyond it), `--oom-score-adj -500`, `--cpus 1`, `shared_buffers=384MB`, `maintenance_work_mem=256MB`. `deploy/ap-pg-dump.timer` starts
`deploy/ap-pg-dump.service` daily at 17:10:15 UTC. `scripts/ap-pg` (Python 3, standard library, the docker CLI) is the
one tool of the service; each verb prints one JSON line on stdout and exits 0 done, 1 failed, 2 usage.

| Verb | What it does |
| --- | --- |
| `prepare` | (`ExecStartPre`) makes `AP_PG_DIR` (default `/var/lib/agent-platform/pg`, mode 0700) with `data/`, `dumps/` and `secrets.json` (0600, root): generated passwords of `postgres`, `corpus_writer` and `corpus_reader`, written once and never rewritten (an invalid file fails the verb and stays as it is). Writes a fresh throwaway bootstrap password to `/run/ap-pg/bootstrap-password` (systemd's `RuntimeDirectory`, 0700) for the image's first `initdb`, and makes `/run/ap-pg/socket` (0700, owner postgres), mounted as the container's `/var/run/postgresql`. |
| `roles` | (`ExecStartPost`) waits until the server answers on TCP inside the container (`AP_PG_WAIT`, default 480 seconds), then over `docker exec -i --user postgres ap-pg psql` (peer) with SQL on stdin: creates or updates the login roles `corpus_writer` and `corpus_reader` and sets the `postgres` password, all from `secrets.json` as SCRAM-SHA-256 verifiers computed by the script (no password reaches the server, its log or the journal); creates the database `corpus` when absent; in it, `CREATE EXTENSION IF NOT EXISTS vector`, `corpus_writer` usage and create on `public` and DML on its tables, `corpus_reader` `SELECT` on `public`'s tables now and, by default privileges of `postgres` and `corpus_writer`, later; creates or updates `ont_engine` (section "The engine's socket") and `kcpalantir_ro` (`LOGIN`, no password, `NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS`; grants come from the dump and `deploy/kcpalantir-feed.sql`). Then writes `pg_hba.conf` and `pg_ident.conf` in the data directory (keeping the first `pg_hba.conf` it replaces as `pg_hba.conf.before-<UTC stamp>`), runs `SELECT pg_reload_conf()` and reads back `pg_hba_file_rules` and `pg_ident_file_mappings`: an error row, a `trust` row, other than the 7 rules or other than the three mappings (section "The engine's socket") fails the verb with `hba_unreadable`. Removes the bootstrap file. Idempotent. |
| `probe` | `{"ok","version","vector","listen","memory","socket"}`: `ok` only when `SELECT 1` answers, extension `vector` is available and `docker port ap-pg 5432/tcp` is `127.0.0.1:5432` alone; `memory` holds `{"current_bytes","anon_bytes","file_bytes","shmem_bytes","limit_bytes"}` read from the container's cgroup v2 `memory.current`, `memory.stat` (`anon`/`file`/`shmem`) and `memory.max` (`"max"` as `null`) under `AP_PG_CGROUP_ROOT` (default `/sys/fs/cgroup`, checking `system.slice/docker-<id>.scope` then `docker/<id>`), or `null` when the container id or cgroup directory is absent; `socket` is true when `SELECT 1` answers as `ont_engine` in the database `corpus` through `/run/ap-pg/socket/.s.PGSQL.5432` without a password, and does not enter `ok`. The deliver health gate of lifecycle-platform runs it beside its other probes (`crates/ap/src/deliver_apollo.rs`). |
| `dump` | as the container's `postgres` (`docker exec --user postgres`, peer), one `pg_dump -Fc` per database (every connectable non-template database but `academy` and `rehearse_*`: `corpus`, `postgres`) as members `<database>.dump` and `<database>.counts.json` (row counts of every `relkind` `r` or `p`, not temporary table outside `pg_catalog`, `information_schema` and `pg_toast`, keyed as `"<schema>"."<table>"` and counted from the same exported snapshot after `pg_dump` ends 0 with `lock_timeout = '5s'` and `statement_timeout` below `AP_PG_SNAPSHOT_TIMEOUT` (120s default, 3600s max); if export or `--snapshot` fails it retries once without it; if snapshot or count fails the dump stays without `<database>.counts.json`, exits 0, named in `counts_missing`) of one tar file `dumps/ap-pg-<UTC stamp>.dump` (0600); keeps the newest 3 and deletes an older one only when `AP_ARCHIVE_STATE/log.jsonl` (default `/var/lib/agent-platform/archive`, read without taking its lock) proves it on Drive (`pg-dumps-old` in `restorable`, `pruned` or `closed` with a SHA-256-verified `<id>.manifest.gz` row matching path without leading `/`, `size` and `mtime_ns`); keeps unproved ones in `kept_not_on_drive` (on exit 0, `AP_PASS` `detail` reports `kept_not_on_drive=<N>`; `archive_log=unreadable` is added to `detail` there, on `low_disk`, and on `dumps_not_on_drive` when `log.jsonl` cannot be read) and fails with `dumps_not_on_drive` (carrying `file`, `removed`, `kept_not_on_drive`) when more than `KEEP + 3` full dumps remain; when free space on `dumps/` is below 10 GiB, runs that retention over existing dumps first and rechecks, still failing `low_disk` (with `removed` and `kept_not_on_drive`) if still below 10 GiB. |
| `dump-hot` | as the container's `postgres`, one `pg_dump -Fc -N public -Z zstd:9` of the same databases as members `<database>.dump` and `<database>.counts.json` (`public` excluded; omitted and listed in `counts_missing` if export or counting fails) of `dumps/ap-pg-hot-<UTC stamp>.dump` (0600); excludes immutable `public` vector tables (~1.65 MiB vs ~551 MiB full dump); tiered retention: newest 8 dumps, newest 1 per UTC hour (24h), newest 1 per UTC day (3d); refuses with `low_disk` when free space on `dumps/` is below 10 GiB. |
| `private-create` | makes the database `academy` and its role `academy_engine`, both named by `engine/crates/ont-pg/private-database.json` (section "The database of personal data"), after a new connection has met the new `pg_hba.conf`; answers `"changed"`, which is `[]` on a second run. Every run makes the server read its files again, so a run that was killed before the reload is mended by the next one. |
| `private-check` | reads the separation back and tries it on the socket; exit 1 with `"wrong"` naming each fact that does not hold. Changes nothing. |
| `dump-private` | one `pg_dump -Fc` of `academy` alone as `dumps-academy/ap-pg-academy-<UTC stamp>.dump` (0600), with members `academy.dump` and `academy.counts.json` (omitted and listed in `counts_missing` if export or counting fails), read back with `pg_restore --list`; the retention and the `low_disk` limit of `dump-hot`. |
| `restore --file <dump> --database <db> --into <name>` | one database's archive out of any of the three dump files, in one transaction, into a scratch database it makes (`rehearse_*`) or into the database itself while that holds nothing of its own; `target_refused` for any other name, `target_not_empty` otherwise. The scratch copy of `academy` belongs to `postgres`, so `ont_engine` cannot open it. |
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
local academy academy_engine peer map=academy
local academy all reject
local all ont_engine peer map=ont
local corpus kcpalantir_ro peer map=kcpalantir
host academy all all reject
host all all all scram-sha-256
```

and `pg_ident.conf` (0600, owner postgres) as

```
ont root ont_engine
kcpalantir kcpalantir-feed kcpalantir_ro
academy root academy_engine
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
next start of `ap-pg.service`, whose `roles` writes the lines again; to keep it, revert this change's
`scripts/ap-pg` first. (The kept file is the image's own, whose local lines admit without a password check.)

```sh
B=$(ls /var/lib/agent-platform/pg/data/pg_hba.conf.before-* | LC_ALL=C sort | head -n 1)
cp -p -- "$B" /var/lib/agent-platform/pg/data/pg_hba.conf
docker exec --user postgres ap-pg psql -U postgres -c 'SELECT pg_reload_conf()'
docker exec --user postgres ap-pg psql -U postgres -c 'DROP ROLE ont_engine'   # optional; after its objects are gone
```

`pg_ident.conf`'s map `ont` stays and admits nobody once no `pg_hba.conf` line names it.

## The database of personal data

`academy` lies on the same server and is apart from `corpus` in every way that this server offers. Its name, its role and
the prefix of its domains stand in one file, `engine/crates/ont-pg/private-database.json`: the engine compiles it in
(`engine/specs/ont/store-pg.md` R49) and `scripts/ap-pg` reads it.

- Doors: `pg_hba.conf` admits `academy_engine` to `academy` alone and rejects every other login to it but the
  container's `postgres`, on the socket and over TCP, before any grant is asked.
- Grants: `PUBLIC` holds nothing on `academy`; `academy_engine` holds `CONNECT` and `CREATE` there and has no password.
- Engine: a domain `academy*` or a schema marked `restricted` is refused in every other database, and every other
  domain is refused in `academy`.
- Dumps: `dump` and `dump-hot` never hold `academy`; `dump-private` holds nothing else.

Limit: both roles are reached by the host's root, through two maps of `pg_ident.conf`. The separation keeps a wrong
marker, a wrong command or a shared dump from mixing the two; it does not keep root out of either.

```sh
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg private-check   # "ok":true, "role_enters":["academy"], "engine_enters":["corpus","postgres"]
```

### Move the Academy's store

`scripts/ap-academy-move` does it, there and back, step by step; its `--help` names each step. It stops at the first
thing that is not as expected, prints one JSON line per step and a last line that says where the data live
(`"store"`) and whether they take a write (`"frozen"`), and can be run again after any stop, a kill included. Before
it: the merged commit is delivered (the installed `ont` and the checkout's `scripts/ap-pg` are of it; the script checks
both). No service restarts, so the store of the work never stands still. Tests: `ci/test_ap_academy_move.py` (every
stop), `ci/test_private_database.py` (there and back on a server of its own, with somebody who writes all the while).

```sh
M="python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-academy-move"
$M status                        # where things stand; changes nothing
$M install --until rehearsal     # the backup script, the database, the rehearsal on a copy: the store is not touched
$M install                       # the same, then the move; last line {"ok":true,...,"store":"postgresql","frozen":false}
$M back                          # the way back, with every action since the move
$M lift                          # after a cut (kill, power loss): ends the freeze that was left, moves nothing
```

What it proves, and why a pasted list of commands did not:

- **The backup is of after the freeze.** `systemctl start` waits for a run that was going on, and `backup-store.sh`
  exits 0 with `backup: busy` when a run by hand holds its lock: neither is a new backup. So the script stops the timer,
  waits until the service has ended and the lock is free, freezes, passes once through the store's write lock (the
  engine looks at `freeze.json` again under it, so no action is in flight any more), starts the backup, and goes on only
  when `last.json` has an `at` in a later second than the freeze, no `code`, and `remote` `copied` or `unchanged`. It
  takes the file that this record names, and compares it with the live store row by row.
- **Nobody goes on with the old store.** A process with a file of the store open, or an engine that was started on it (it
  keeps the backend it found), stops the move and is named by its pid. `lift` looks once more, each time and in both
  directions: with the marker, for whoever has kept SQLite (`store_in_use`); without it, for whoever is still connected to
  `academy` (`database_in_use`), also when `back` is run again after a kill. A database that is dropped or down does not
  stop `back`; while it is down, only an engine that was started on the store and does not have its SQLite file open
  does, because it may connect again.
- **The store writes from `freeze` until `lift` nowhere; reads go on.** A stop in between puts it back where it was
  (`install`: SQLite; `back`: PostgreSQL, or SQLite when a killed run had taken the marker away already), unfrozen, with
  the timer running. After `lift` a stop of `install` leaves it on PostgreSQL, and the next `install` does the rest.
- **A stop asks the same before it unfreezes.** Whoever opened the store meanwhile has the one that the stop leaves. Then
  `install` or `back` ends with `freeze_stays` and `"frozen":true`: the detail says who it is, `"after"` what had stopped
  the verb. When that process has ended, `$M lift`, or the same verb again. When the backup timer does not start either,
  the code is `timer_stopped`, `"after":"freeze_stays"`, and who it is stands in `"after_detail"`.
- **The pupil-name readers can read the store before and after.** Step `names` runs after `preflight` and before
  anything of the store or the database is touched (also with `--until rehearsal`): it runs `ap-pupil-terms` and
  `ap-live-copy` beside `AP_MOVE_TOOL` (`--check-store --academy-db <live>`), and both must answer the live store with
  the same count (else `names_unread`, naming only the program and its code or `no answer`). Inside step `marker`,
  after comparing the roster with the backup and while still frozen, it asks both again: both must answer `postgresql`
  with at least the count from before and agree with each other (else `names_unread` or `names_differ`, and the move
  returns to SQLite; after a kill that found the marker set, they must agree with each other). `back`, `lift` and
  `status` do not ask.

**When a verb was cut and nobody can end it now**, `lift` lets the store take writes again. A stop or a signal undoes the
freeze by itself unless it says `freeze_stays`; a kill or a power loss leaves it, and the terminal then reads but takes no
note. `lift` works on the
store that `backend.json` names (SQLite without one) and takes the freeze away when that store answers with its schema
version and its roster, no transaction from before is open, and nobody is left who would write into the other store. The
backup timer runs again. It never exports, swaps, removes or renames a store, writes no marker and waits for no backup.
A timer may call it every few minutes: each look waits 5 seconds at most, and each read of a store ends after 60.

- `freeze_stays`: the freeze is still there and nothing was changed. The detail begins with the cause: `read_failed`,
  `transaction_open` or `store_locked`, `store_in_use` (started on SQLite before the marker, or has a file of it open),
  `database_in_use` (still connected to `academy` though SQLite is the store), `marker_foreign`. End the cause, or call
  it again.
- `freeze_foreign`: somebody else has frozen the store; ask them.
- `already_running`: another verb of this script is at work, an `install` or `back` that freezes the store for good reason
  among them. Nothing was looked at or changed, and nothing is to be done: that verb ends its freeze itself, and if it is
  cut, the next call finds it. The exit status is 1 here too, so whoever calls `lift` from a timer counts this answer as
  no failure.
- `timer_stopped`: the store takes writes, but the hourly backup does not run: `systemctl start ont-backup-academy.timer`.
  A later `lift` finds no freeze and does not start it.

Then run the cut verb again, when there is time. It goes on as after any other stop, with what was written in between: an
`install` cut before the marker begins anew, one cut after it does the rest on PostgreSQL, and `back` exports again.

The marker, `/var/lib/ontology-platform/academy/backend.json` (0600), which only a host that is being recovered gets by
hand:

```json
{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"academy","user":"academy_engine","domains":[{"name":"academy_memory","pg_schema":"academy_memory"}]}
```

`academy_memory.sqlite` stays where it is for 30 days; with the marker set nothing opens it, and it grows old from the
first action on: never remove `backend.json` by hand, `back` exports first. Nothing removes it after the 30 days
either; the rule below holds for it too. `edu-ops` keeps its cache in a SQLite file
that it opens itself (`/var/lib/academy-read/edu-ops-cache.sqlite`), so a marker does not concern it.

The engine's domain `academy_read` is different: a marker makes the engine open no SQLite file of that directory
(`unknown_domain`, the failure of 2026-12-19), so it gets the directory `/var/lib/ontology-platform/academy-read`
without a marker. No job backs that directory up, because the domain can be made again: its schema is
`ontology/academy-read.schema.json` of academy-platform, its rows come from `ont index` over the spool of LMS records
(`docs/academy-capture.md` there), and `edu-ops` runs no index into it (`cli.ts` passes `ontRunner: null`). On
2026-12-24 it held no row. A row found at the move stops it (`cache_holds_rows`): then somebody uses the domain, and it
needs a backup first.

### After the way back: the older store that is kept

Each `back` from PostgreSQL keeps the SQLite file that the export replaced as
`/var/lib/agent-platform/academy-move/academy_memory.before-<stamp>.sqlite` (0600, the name is in the step `swap`), in
plain, with everything personal in it, and no backup job reads or prunes it. Mostly there is one, the store as it stood
at the move. When `back` was cut or stopped after its swap and run again, there are more: the **oldest** `<stamp>` since
that move is the store at the move, each later one is only the export of the run before.

- When it may go: `back` has ended with `"ok":true` (its step `backup` proves a copy of the present store), 30 days
  have passed since, and a drill of the Academy (`ap-restore-drill-academy.service`) has passed after the way back. Until
  then it is the one file that shows what the store was before the move.
- By whom: never by itself. No script, timer or agent removes it, because deleting data is the user's word: whoever
  leads the work names the file, which of the two it is, and the three facts to the user, and removes that one file only
  after a yes to it.

### Before a revert of this change

```sh
$M back --everything             # the way back, a proven backup of the SQLite store, then DROP DATABASE academy, the
                                 # scratch copies of it that a killed drill or `install` left, its role, and the backup
                                 # script that was installed before
```

By then the store is on SQLite and takes writes, whatever stops the last step, `drop`; after each stop, a kill included,
the same command does the rest.

- `drill_runs`: a restore drill of the Academy runs (its unit, or a drill by hand, which holds
  `/var/lib/agent-platform/pg/restore-drill-academy.lock`). Its copy is one of those to drop, so the step waits 15 minutes
  and then stops with nothing dropped. When the drill has ended, again.
- `drill_unknown`: that lock cannot be opened, so nobody can say whether a drill runs; nothing is dropped.
- `role_in_use`: the role owns what lies in a copy of another name, which somebody restored by hand; it is named. When
  nobody needs it, `ap-pg scratch-drop <name>`, then again.

Then revert. In the other order the older `ap-pg` does not know the private database: `dump` and `dump-hot` would write
its rows into the dumps of the work, and those to the remote of the work. The dumps already made
(`/var/lib/agent-platform/pg/dumps-academy/` and `pg-academy-*` on the Academy's remote) and
`/var/lib/ontology-platform/academy-read` stay; the lines of `pg_hba.conf` go with the next start of `ap-pg.service`
and admit nobody without the database.

### After the move

The Academy has a monthly drill of its own (`ap-restore-drill-academy.service`, apart from the drill of the work, so that
a failure of one hides nothing of the other). It restores the newest copy of the Academy's remote: before the move
`academy_memory-*.sqlite.gpg`, after it `pg-academy-*.dump.gpg`, into a scratch database that belongs to `postgres`. A
scratch database that a killed drill left is a full copy of the store: the next drill of the Academy drops it, also when
the store has gone back to SQLite meanwhile. One drill of a database runs at a time: a second one waits 5 minutes for the
first, then fails with `drill_running`, which says nothing about the backup.

`ap deliver` refreshes the DDL of `work` and `corpus` only. After an engine change of the DDL, by hand, with a dump of
the schema that has been restored once (the engine asks for its manifest):

```sh
P="python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg"
D="--database academy --schema academy_memory"
$P dump-domain $D                                        # "file": /var/lib/agent-platform/pg/ddl-backups/ap-pg-domain-academy-academy_memory-<stamp>.dump
$P verify-dump --file <that file> $D --verify-restore    # "manifest": <that file>.verify.json, "staging_restore_verified":true
ONT_ROLE=academy ont pg refresh-ddl --sql-store /var/lib/ontology-platform/academy --domain academy_memory --verified-backup <the manifest>
```

That dump holds the Academy's rows in plain and is pruned by nothing: remove it and its manifest when the refresh is
read back.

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

Stop all store writers before restoring a full dump (`ap-pg-2*.dump`, never a hot dump `ap-pg-hot-*`):

```sh
F=$(ls /var/lib/agent-platform/pg/dumps/ap-pg-2*.dump | LC_ALL=C sort | tail -n 1)
W=$(mktemp -d) && tar -xf "$F" -C "$W" && ls "$W"                  # corpus.counts.json corpus.dump postgres.counts.json postgres.dump
S=$(systemctl is-active --quiet ont-serve.service && echo ont-serve.service || true)
T=$(systemctl list-unit-files --no-legend 'ap-*.timer' 'ont-backup.timer' | awk '$2=="enabled"{print $1}')
[ -z "$S$T" ] || systemctl stop $S $T                              # wait until no timer service, ap-unit-*, or writer is active
docker exec -i --user postgres ap-pg pg_restore -U postgres -d corpus --clean --if-exists < "$W/corpus.dump"
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-pg roles   # grants and default privileges again
[ -z "$S$T" ] || systemctl start $S $T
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
| `deploy/ap-pg-dump.timer` | Daily full (`17:10:15 UTC`) | Runs `scripts/ap-pg dump` daily at `17:10:15 UTC` with `KEEP = 3` (~1.65 GiB total, including `public.corpus_chunks`), deleting older full dumps only when proved on Drive in `pg-dumps-old` (`restorable`, `pruned` or `closed`) and failing `dumps_not_on_drive` if more than `KEEP + 3` remain. |
| `deploy/ap-pg-dump-hot.timer` | Every 15m (`*:03,18,33,48:15 UTC`, plus `ont-backup` at `:00`) | Runs `scripts/ap-pg dump-hot` (`pg_dump -Fc -N public -Z zstd:9`, excluding `rehearse_*` and `academy`) with tiered retention (`8` recent, `24` hourly, `3` daily) and a 10 GiB free-space floor. Hot dumps exclude `public`, so Ontology schemas must not reference non-extension objects in `public`. |
| `scripts/ap-pg` | Split full + hot | `dump` keeps flat `KEEP = 3` for full backups and deletes older ones only when proved on Drive (`kept_not_on_drive`, failing `dumps_not_on_drive` when more than `KEEP + 3` remain); `dump-hot` keeps tiered `8/24/3` for hot (`-N public -Z zstd:9`) backups and refuses with `low_disk` below 10 GiB free on `dumps/`; `dump` deletes proved older dumps first and fails `low_disk` if still below 10 GiB. |
| `scripts/backup-store.sh` | PG-aware | Copies the dump of the marker's database: `dump-hot` for `corpus` (remote name `pg-hot-…`), else `dump-private` (`pg-<database>-…`), and refuses an answer that names another database. Key file and remote directory are those of the job's own configuration. |
| `scripts/restore-drill.sh` | PG-aware | Restores the newest `pg-hot-*.dump.gpg` for a marker on `corpus`, `pg-<database>-*.dump.gpg` for one on another database (both via `ap-pg restore` with `--exit-on-error --single-transaction`; private copies closed to `ont_engine`), `<AP_DRILL_DOMAIN>-*.sqlite.gpg` without a marker; fails `remote_backup_old` above 26 hours (`remote_backup_future` when more than 1 hour in the future, `remote_stamp_invalid` on unparseable stamp); on PostgreSQL, compares every restored table count both ways against `<database>.counts.json` (`restored_counts_differ`, `dump_counts_missing`, `dump_counts_invalid`). |
| `scripts/ap-pupil-terms` | PG-aware | Reads `backend.json` beside `--academy-db` through `scripts/ap_pupil_store.py` (reusing `read_backend_marker` and `pg_query_unix` from `scripts/ap-storage-check`). On `postgresql`, queries `"<pg_schema>"."history"` and `"<pg_schema>"."heads"` in one statement over the marker's Unix socket (peer auth, no password, retracted rows included, never opens SQLite or falls back). Refuses `store_moved` (invalid/unreadable/link/non-regular/other-backend/changed marker), `store_unreadable` (missing domain, unreachable/failing socket, bad row), or `store_empty` (exit 1, old list unchanged). Supports `--check-store`. |
| `scripts/ap-live-copy` | PG-aware | Reads the live academy store through `scripts/ap_pupil_store.py` (same marker and Unix socket behavior as `ap-pupil-terms`, never falls back to SQLite). Any reader refusal (`store_moved`, `store_unreadable`, `store_empty`, including missing or empty store) aborts before packing or sending with `student_terms_failed` and the reader code on stderr (exit 3). Supports `--check-store` with no backup config, lock, or copy. |

Hot restore procedure (`ap-pg-hot-*.dump` contains only non-`public` schemas; **do not** run `pg_restore --clean --if-exists` against the live `corpus` database because `pg_dump -Fc -N public` can omit/conflict with `public` objects and `DROP EXTENSION vector` fails):

1. Extract `<db>.dump` from the chosen `dumps/ap-pg-hot-<UTC stamp>.dump` tar archive into a `0700` scratch directory.
2. Restore into a scratch database created with `scripts/ap-pg scratch-create rehearse_restore_<stamp>` (e.g. `pg_restore -U postgres -d rehearse_restore_<stamp> --no-owner --no-privileges <db>.dump`), verify row counts/digests, or restore only the target hot schemas (`--schema=<schema> --clean --if-exists`) after stopping writers.
3. For a full disaster recovery including `public.corpus_chunks` and extensions, restore from the daily `ap-pg-<UTC stamp>.dump` first and replay the newest `ap-pg-hot-*.dump` schema-by-schema.

Verify the served release vector check read-only:

```sh
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-storage-check | python3 -c 'import json,sys; d=json.load(sys.stdin); print(d["backend"], d["vectors"])'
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
