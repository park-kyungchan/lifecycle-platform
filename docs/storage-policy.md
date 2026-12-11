# Storage policy

This page is the written storage policy of the platform's host: for each kind of data it says whether the data goes to the Ultra Drive, to GCS, stays on the VPS or goes nowhere, how the Drive is divided into areas and through which remote each area is reached, and how long each class is kept. The Lead of a writer reads it before the writer is built, finds the row for its data, and cites the row's remote and retention on its page. Its design record is `docs/designs/drive-ultra-consolidation.md` (sections 2, 9 and 10); the contract of the archive tool is `specs/ap/archive.md` (R5 and R40 name the classes); the host steps are in `deploy/README.md`. A remote is named here by its name, an area by its folder name: no folder id, account address or client id is written in this repository.

## Decision table

One row a kind of data. A kind of data that has no row has no home yet: it gets its row here before its first write (see "A new writer").

| Kind of data | Home | Remote and path | Rule |
| --- | --- | --- | --- |
| The store backups (`ont backup` copies of every domain) | Drive | `gdrive-lifecycle`, `00-system/vps-store-backup-enc` | Encrypted with `gpg` to the recipient of `/etc/agent-platform/backup.json`, the plain copy never leaves the host. Keep 24 and 30 daily (`keep`, `keep_daily` of that file). The script deletes on the remote only names of its own form, beyond that count. |
| The archives of the classes of `specs/ap/archive.md`: `session-records` (R5) and `task-dirs` (R40), each with its manifest and, for `task-dirs`, the git bundles of commits no ref reaches | Drive | `gdrive-lifecycle`, `00-system/vps-session-records-enc` | Encrypted to the same recipient, one object an archive, read back and proved restorable before anything local is deleted. Never deleted on the remote by a tool. The local files are pruned only under an owner word naming `ap-archive:<class>:<id>`. |
| Academy reports and papers | Drive | `gdrive-academy`, by the uploader's folder id, in `10-academy` | Written by the Academy uploader alone. Student papers are student text: see the last row. |
| Engineering documents | Drive | `20-engineering`, through `gdrive-20-engineering` | Moved and read by the Lead. No timer writes here. |
| Personal files | Drive | `30-personal`, through `gdrive-30-personal` | Moved and read by the Lead. No timer writes here. |
| Batch input and output of cloud jobs | GCS | a bucket of the job | Not an archive home: a job's objects are not the copy of record of anything this host deleted. |
| Working state: the stores, worktrees, sessions younger than the class age | The VPS only | this host's disk | The Drive is never mounted as working storage. |
| Rebuildable build output: `target`, `node_modules`, `.venv` | Nowhere | none | Rebuilt by a build. `task-dirs` lists such a directory as a `rebuildable` row with its bytes and never uploads it; its removal waits for the owner's word and the checks of `specs/ap/archive.md` R40 and R41. |
| Student or private text | Never leaves the host unencrypted | the VPS, or an encrypted object of a row above | A class that holds it reaches the Drive only as an encrypted archive; nothing of it is written to a public repository, a log or a message. |

## The areas

The Ultra Drive's root holds four areas, each a folder:

- `00-system`: what this host writes by timer or tool: the store backups (`vps-store-backup-enc`), the archives (`vps-session-records-enc`) and the older backup folders moved from the old layout.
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

- Session records: archived after 14 days; the local files are pruned afterwards on the owner's word for that archive, one word an archive.
- Task directories of closed intents (the later class of R40): archived when no open intent names them and they are untouched for over 7 days (the cutoff of R40), then pruned on the owner's word.
- Install binaries: those older than the rollback window of `ap deliver` (the kept copies a rollback restores, `specs/ap/deliver.md` R17 and R18) may leave the host; none of this is built yet and it takes its row when a writer exists.
- The remote archives are kept: no tool deletes them. The store backups keep 24 and 30 daily.

## The risk

`gdrive-ultra` and its area aliases (scope `drive`) can delete any object of the Drive, and after a prune the archive is the only copy; they are used by the Lead and by no timer, and the Drive's trash keeps a deleted object 30 days (design 9.10, 10.6). A remote that cannot delete is not possible with Drive scopes, so the protection is `gdrive-lifecycle`'s narrower scope, the encrypted copy count of the store backups and the restore drill.

## A new writer

A new writer to the Drive, to GCS or to a new place on this host gets its row in the decision table, with its remote, its area and its retention, in a pull request that merges before the writer's first write. A writer that would use a remote of scope `drive` from a timer is not admitted.
