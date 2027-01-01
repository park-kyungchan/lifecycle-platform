# Storage policy

This page is the written storage policy of the platform's host: for each kind of data it says whether the data goes to the Ultra Drive, to GCS, stays on the VPS or goes nowhere, how the Drive is divided into areas and through which remote each area is reached, and how long each class is kept. The Lead of a writer reads it before the writer is built, finds the row for its data, and cites the row's remote and retention on its page. Its design record is `docs/designs/drive-ultra-consolidation.md` (sections 2, 9 and 10); the contract of the archive tool is `specs/ap/archive.md` (R5 and R40 name the classes); the host steps are in `deploy/README.md`. A remote is named here by its name, an area by its folder name: no folder id, account address or client id is written in this repository.

## Disk: what stays, moves, goes

1. Can Git, a registry or a build make it again? Delete it; never archive it.
2. Is it live (database, open file, worktree, open unit, held path, or used within the idle days of its row in `scripts/ap-shelf.json`)? It stays.
3. Everything else that is closed and idle for the days of its row (`scripts/ap-shelf.json`: Helium 1, Claude and Codex 3, runs and work 7, dumps 2; for a class of `ap-archive` its own age) may move to Drive.
4. Move only through `ap-shelf` (the rows and ages of `scripts/ap-shelf.json`, `specs/ap/shelf.md`) or a class of `ap-archive`. No row and no class: it stays; propose one. `ap-shelf.timer` runs `ap-shelf pass` daily at 19:50 UTC.
5. Never archive a home, a credential file or a raw database directory. Dump a database first.
6. `edu-*` and `phone-*` stay until the owner names them.
7. Archive a class only when it holds 512 MiB or more.
8. States: `verified` = uploaded. `restorable` = downloaded, decrypted, every file hash equal. Only `restorable` permits deletion.
9. Prove with `ap-archive prove <id>` (which runs `check-restore`) on this host. The key lives in `/dev/shm` for that run only. Never print it.
10. Delete archived data only with `ap-shelf put`, `ap-shelf pass` or `ap-archive prune`, never `rm`. `ap-shelf` deletes a unit in the same run that proved its copy equal, without a day of waiting and without a word for each unit: the owner's words of 2026-12-27, 2026-12-30T08:12Z, 09:30Z and 09:35Z cover its rows. `ap-archive prune` needs the owner's word naming `ap-archive:<class>:<id>` (one word, one archive) or a standing policy.
11. A directory goes whole or not at all.
12. If the data exists nowhere else, a second encrypted copy outside this Drive account comes first, unless the owner waives it. He waived it on 2026-12-27 for conversations, sessions, database dumps and past work, evaluation and review records.
13. After each pass, copy the index and manifests, encrypted, to Drive.
14. On any error keep the local file, report the code, do not repeat.
15. Never delete on Drive.
16. Afterwards report the `id`, `bytes_freed` and `df` before and after.

### Prove and restore

- Prove an uploaded, verified archive restorable on this host: `ap-archive prove <id>`
- Restore an archive into an empty directory: `ap-archive restore <id> --into <dir> --key-file <key-path>`

## Decision table

One row a kind of data. A kind of data that has no row has no home yet: it gets its row here before its first write (see "A new writer").

| Kind of data | Home | Remote and path | Rule |
| --- | --- | --- | --- |
| The store backups (`ont backup` copies of every domain) | Drive | `gdrive-lifecycle`, `00-system/vps-store-backup-enc` | Encrypted with `gpg` to the recipient of `/etc/agent-platform/backup.json`, the plain copy never leaves the host. Every copy stays: the script deletes nothing on the remote, and `keep` and `keep_daily` of that file are ignored. |
| Data that exists once (`host/private-copy.json`: `edu-lessons`, small academy/tool state, bundles of unpushed commits and of repositories gone from GitHub, the data of Studio with a dump of its database, the `.git` of `platforms/studio`, the academy's task directories and finished papers; the private programs of `host/programs.json` that `left_out` does not name, and `open-refused` for files refused by name in open program homes) | Drive | `gdrive-lifecycle`, `00-system/vps-private-copy-enc` | Encrypted with `gpg` to the recipient of `/etc/agent-platform/backup.json` (`AP_BACKUP_CONFIG`); plain data lives only in a mode-`0700` directory of `/dev/shm` (bounded at 500 MiB per set). Each upload is fetched, decrypted and compared file-by-file. Every copy of every set stays for good, by the owner's word of 2026-12-31: `scripts/ap-private-copy` deletes nothing on the remote. It exits 1 after copying when a directory directly under `/root/workspace/work`, `/root/workspace/archive` or `/root/workspace/tools` is in no copy and not named in `left_out` (`specs/ap/archive.md` R66 says which count). What `left_out` names is in no copy; it is named every night, and what `waits for` a word there also ends the run with exit 1 while it is worked on. A directory named `real` is in none of these copies, on no shelf and in no archive of `task-dirs` or `archive-cold`: what lies only there exists once. The one exception is what the table `real` of `host/private-copy.json` names by the owner's word (the lesson page's and four of the academy's): it is in this encrypted copy, and in no other. This holds for the directory, not for Git's history: a commit that took a `real/` in is copied with its repository, so never commit one. |
| The archives of the classes of `specs/ap/archive.md`: `session-records` (R5) and `task-dirs` (R40), each with its manifest | Drive | `gdrive-lifecycle`, `00-system/vps-session-records-enc` (`session-records`) and `00-system/vps-task-dirs-enc` (`task-dirs`) | Encrypted to the same recipient, one object an archive, read back and proved restorable before anything local is deleted. Never deleted on the remote by a tool. The local files are pruned only under an owner word naming `ap-archive:<class>:<id>`. `ap-disk-series.service` runs non-destructive `plan`/`upload --verify`/`upload` only (never `prune`). |
| What `ap-shelf` moves: idle conversations, sessions, runs, task directories, dumps (rows of `scripts/ap-shelf.json`), and its index `cards.jsonl` | Drive | `gdrive-lifecycle`, `shelf/` and `shelf/cards/` | Encrypted with `gpg` to the same recipient, one object for up to 200 units, read back and compared before the local copy goes in the same run. A conversation, session or run that only a protected word, or a listed directory it worked in, holds goes the same way once it is as old as `protected_days` of its row says (1, 3 or 7 days; `specs/ap/shelf.md` R25). Never deleted or overwritten on Drive. Found with `ap-shelf find`, brought back with `ap-shelf get`. |
| PostgreSQL dumps (`pg/dumps/`) `[draft]` | VPS + Drive | local newest 1–2 in `/var/lib/agent-platform/pg/dumps/`; older dumps in `gdrive-lifecycle`, `00-system/vps-pg-dumps-enc` (pending writer) | `[draft]` Encrypted to the same recipient before older dumps leave the host; live `pg/data` never leaves the VPS. |
| Evaluation and unit evidence (`evals/`, `units/`) `[draft]` | Drive (cold) | `gdrive-lifecycle`, `00-system/vps-evals-units-enc` (pending writer) | `[draft]` Active/recent runs stay on the VPS; cold runs leave only as encrypted archives after manifest verification. |
| Unattached Docker volumes `[draft]` | Inspect then Drive (if non-reproducible) | `gdrive-lifecycle`, `00-system/vps-docker-volumes-enc` (pending writer) | `[draft]` Never delete blindly; confirm no container mounts the volume and snapshot non-reproducible data encrypted before removal. |
| Superseded releases (`/opt/phone-agent.old`, old `corpus-releases/`) `[draft]` | Drive (cold) | `gdrive-lifecycle`, `00-system/vps-releases-enc` (pending writer) | `[draft]` Keep `current` + `previous` (2 releases) of `corpus-releases/` local; archive older releases and confirmed-unused `.old` trees encrypted before removal. |
| `ont/v2/backup/*.sqlite` hourly snapshots `[draft]` | VPS + Drive | `gdrive-lifecycle`, `00-system/vps-store-backup-enc` | `[draft]` Target: keep newest 3 local hourly snapshots plus `work-install.sqlite` once Drive copy verified (remote retention 24 + 30 daily is active). |
| `install/ap.before-*` rollback binaries `[draft]` | VPS only | `/var/lib/agent-platform/install` | `[draft]` Target: keep newest 10 `ap.before-*` copies plus `policy.json` and `vps-ops` (no retention count is set in `specs/ap/deliver.md` yet). |
| Academy reports and papers | Drive | `gdrive-academy`, by the uploader's folder id, in `10-academy` | Written by the Academy uploader alone. Student papers are student text: see the last row. |
| Engineering documents | Drive | `20-engineering`, through `gdrive-20-engineering` | Moved and read by the Lead. No timer writes here. |
| Personal files | Drive | `30-personal`, through `gdrive-30-personal` | Moved and read by the Lead. No timer writes here. |
| Batch input and output of cloud jobs | GCS | a bucket of the job | Not an archive home: a job's objects are not the copy of record of anything this host deleted. |
| Working state: the stores, worktrees, sessions younger than the class age | The VPS only | this host's disk | The Drive is never mounted as working storage. |
| Rebuildable build output: `target`, `node_modules`, `.venv` | Nowhere | none | Rebuilt by a build; whoever ended the work removes the worktree. |
| Student or private text | Never leaves the host unencrypted | the VPS, or an encrypted object of a row above | A class that holds it reaches the Drive only as an encrypted archive; nothing of it is written to a public repository, a log or a message. |

## The areas

The Ultra Drive's root holds four areas, each a folder:

- `00-system`: what this host writes by timer or tool: the store backups (`vps-store-backup-enc`), the archives (`vps-session-records-enc`, `vps-task-dirs-enc`), the encrypted copy of data that exists once (`vps-private-copy-enc`), and the older backup folders moved from the old layout.
- `10-academy`: the Academy's reports and papers and the folders of the teaching work.
- `20-engineering`: engineering documents and the ontology and platform material.
- `30-personal`: personal and family files and the rest.

A folder that has not yet found its area waits at the root until its move is checked (design 10.1).

## The remotes

- `gdrive-lifecycle`: scope `drive.file`, its root the folder `00-system`; the only remote a timer writes through. Its scope lets it reach only what its own client made, so it cannot delete the other areas.
- `gdrive-academy`: the Academy uploader's remote, which writes by a folder id; moving the folder to `10-academy` did not change the id.
- `gdrive-00-system`, `gdrive-10-academy`, `gdrive-20-engineering`, `gdrive-30-personal`: aliases of `gdrive-ultra` (scope `drive`), one for each area, with no token of their own. The Lead uses them for moves and reads; no timer uses them.
- `gdrive-personal-old`: the old account, read only.

The root of `gdrive-lifecycle` is the folder `00-system` by its `root_folder_id`, a setting of the host's rclone configuration that no file of the repository holds; a rebuilt host makes it again before the first backup, else the backup and archive folders are written at the Drive root (design 10.7).

## Retention

- **VPS `/` free-space floor:** about 30 GB (27.9 GiB) stay free on `/`, by the owner's word (request `act-rq-a6bba7bca5be7669ca40bffb284d5c55`; the figure is measured as criterion `act-rq-ecea1e24087bc926c43e6f1d457a6cad` of the intent `host`, and every other text points here instead of repeating it); hard floor `>= 10 GiB` free. `ap-disk-series.service` runs `scripts/ap-disk-archive-hook` to perform non-destructive ciphertext offload (`upload --verify`, `plan`, `upload`) to `gdrive-lifecycle:` whenever `/` free `< 30 GiB` or reclaimable bytes `>= 1 GiB` (never `prune`; skips any class with an `uploaded`, `verified`, or `restorable` record).
- Session records: archived after 7 days; the local files are pruned afterwards on the owner's word for that archive, one word an archive.
- Task directories of closed intents (R40): archived to `00-system/vps-task-dirs-enc` when no open intent or active hold names them and they are untouched for over 7 days, then pruned on the owner's word.
- Rebuildable build output (`target`, `node_modules`, `.venv`): nowhere; rebuilt by a build; whoever ended the work removes the worktree (`plan-rebuildable` and `prune-rebuildable` were retired, `specs/ap/archive.md` R41).
- `[draft]` Store backups (`ont/v2/backup/`): target keeping newest 3 local hourly snapshots plus `work-install.sqlite` after Drive verification; remote keeps 24 hourly and 30 daily.
- `[draft]` PostgreSQL dumps (`pg/dumps/`): target keeping newest 1–2 local dumps; older dumps move encrypted to `00-system/vps-pg-dumps-enc` before local removal (pending writer). Live `pg/data` stays on the VPS.
- `[draft]` Evaluation and unit evidence (`evals/`, `units/`): archive cold runs encrypted to `00-system/vps-evals-units-enc` before local removal (pending writer).
- `[draft]` Docker volumes: unattached volumes are inspected before pruning; non-reproducible data is archived encrypted first (pending writer).
- `[draft]` Releases (`corpus-releases/`, `/opt/phone-agent.old`): target keeping `current` + `previous` (2 releases) of `corpus-releases/` local; archive older releases and confirmed-unused `.old` trees encrypted before removal (pending writer).
- `[draft]` Install binaries (`install/ap.before-*`): target keeping newest 10 rollback copies plus `policy.json` and `vps-ops` (pending writer; no retention count is yet specified in `specs/ap/deliver.md`).
- The remote archives are kept: no tool deletes them. The store backups (`scripts/backup-store.sh` ignores `keep` and `keep_daily`) and the private copies (`vps-private-copy-enc`) are kept too. The one exception is the open copy (`vps-live-copy-enc`), which keeps the newest seven.

## The risk

`gdrive-ultra` and its area aliases (scope `drive`) can delete any object of the Drive, and after a prune the archive is the only copy; they are used by the Lead and by no timer, and the Drive's trash keeps a deleted object 30 days (design 9.10, 10.6). A remote that cannot delete is not possible with Drive scopes, so the protection is `gdrive-lifecycle`'s narrower scope, the encrypted copy count of the store backups and the restore drill.

## A new writer

A new writer to the Drive, to GCS or to a new place on this host gets its row in the decision table, with its remote, its area and its retention, in a pull request that merges before the writer's first write. A writer that would use a remote of scope `drive` from a timer is not admitted.
