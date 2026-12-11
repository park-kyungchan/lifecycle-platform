# DESIGN: the Ultra Drive as the first off-host home (drive-ultra-consolidation)

Design Lead: Fable, session 6c6bcf42, 2026-12-11, named by request act-rq-d2464b0e. Intent
`drive-ultra-consolidation`, amended on 2026-12-11 and confirmed by request act-rq-bc947e5f (11:37Z). Entry mode:
design_first. Tier: High (deploy, deletion of host data). Revision 1: not yet attacked. Execution is a later wave of an
Opus Lead in a session of its own (request act-rq-e9457fa6). Corpus pinned by `ci/corpus-pin.txt`. Palantir's
documentation decides method; a talk says what a team did and decides nothing. A statement marked (inferred) is the
design Lead's reasoning; (estimate) is a number not yet measured. This record names no person, account or private
folder: areas are named by their number.

## 0. Verified facts (read 2026-12-11 between 11:02Z and 11:48Z; lifecycle-platform c8209510, store work@38)

Measures:

- F1. Free space on `/`: 21.14 GiB at 2026-12-10T03:32Z and 17.47 GiB at 2026-12-11T03:32Z (the two samples of
  `/var/lib/agent-platform/measure/disk.jsonl`), 16.65 GiB at 11:33Z (`df -B1 /`). The floor the intent names is
  23 GiB. The series' `top_dirs` explain 0.69 of the 3.67 GiB the disk lost in that day. A walk of `/` at 11:29Z
  finds 5.13 GiB of files written in the last 24 hours; the largest part is the store directory with its hourly
  backups (1.26 GiB).
- F2. Local bytes by class (walk at 11:33Z, GiB): task directories under `/root/workspace/work` with no open intent
  21.70 in 68 directories, of which 12.89 in 41 directories untouched for over 7 days; session records older than 14
  days 6.85 (`/root/.claude/projects` 4.55 in 9,334 files, `/root/.claude/homes` 2.30 in 96,599 files of 1,388 stage
  homes); unit directories of ended units 1.42; evals older than 14 days 1.02; reviews older than 14 days 0.29;
  install binaries older than 7 days 0.42; `/tmp` older than 7 days 1.85.
- F3. The Drive (`rclone about gdrive-lifecycle:`, 11:30Z): 24.5 GiB used of 20 TiB. It holds
  `vps-store-backup-enc` (78 files, 1.03 GB) and `vps-session-records-enc` (one archive of 2026-12-09, records older
  than 30 days, made by hand: no tool for it is installed). Its top level is flat: no area folder exists.

Mechanisms that exist:

- F4. `scripts/backup-store.sh` copies each store backup, encrypted with `gpg --encrypt --recipient-file` in a GnuPG
  home of the run, to the remote of `/etc/agent-platform/backup.json` (today `keep` 24, `keep_daily` 30) and prunes
  only names of its own form; no private key is on this host (its header, lines 1 to 22; the encryption, lines 190 to
  199).
- F5. `scripts/restore-drill.sh` fetches the decryption key from the secret manager into a 0700 directory under
  `/dev/shm`, decrypts the newest store backup, checks it and records one `eval_run` of suite
  `backup-restore-drill`. One run passed on 2026-12-09T02:26:42Z (started by hand). Its timer
  (`OnCalendar=*-*-01 04:00:00 UTC`) has not fired yet.
- F6. `scripts/ap-disk-series` exits 1 when one `du` passes its bound (`DEFAULT_DU_TIMEOUT` 60 seconds, line 36;
  the exit, line 287). It ended failed on 2026-12-10 and 2026-12-11 after writing its line; the finding
  `watch-services-8b21118d661360b3` is open.
- F7. The unit files of `deploy/` run these scripts from the workspace checkout
  (`/root/workspace/platforms/lifecycle-platform/scripts/...`), not from an installed copy. `ap deliver` installs
  the unit files (`specs/ap/deliver.md` R48 to R50) and two runner scripts beside `ap` (R77 to R79), no other script.
- F8. A deletion is an off-store act of class `deletion`: `grant_owner_word` with a target of at most 300 bytes, the
  act, then `use_owner_word`. One request grounds one live word and a word is used once.
- F9. The stream `tar | zstd | gpg --encrypt --recipient-file | md5sum` runs on this host with no file staged
  (11:42Z, three small files, output discarded; nothing was uploaded).
- F10. No code removes a stage home: `rg homes crates/ap/src/run.rs crates/ap/src/run/` finds no remove, prune or
  clean (11:46Z).

User decisions:

- U1. Only the Ultra Drive is used (act-rq-ce4949a3). U2. The old account shares the Ultra storage through the
  family group instead of being shrunk (act-rq-851d574b). U3. A written policy with four areas (00 system, 10
  academy, 20 engineering, 30 personal) and one remote an area (answer of 2026-12-10 on lifecycle-intent-discovery).
- U4. The intent is reopened, the disk first, and the 20 TiB are used actively (act-rq-d2464b0e, 2026-12-11).
- U5. The amended card is confirmed with its exclusions: no mount of the Drive as working storage; GCS only for
  batch input and output (act-rq-bc947e5f).
- U6. The first unit is the session records older than 14 days: an encrypted archive on the Drive, checksum
  verified; the local delete waits for a separate word (same request).
- U7. Design, plan and first pages by the Fable Lead; an adversarial evaluation by another model family; execution
  by an Opus Lead (act-rq-e9457fa6).

Departures: U4 replaces two answers of 2026-12-10 ("machine bulk goes to GCS", "nothing is moved there to fill
space"). Criterion "active use" asks that each archive is recorded in the store; wave 1 records it in a host log and
the store object follows in wave 2 (section 2.5). Criterion "restore points and a drill" was written with the
baseline "no drill record": F5 corrects it, one drill passed on 2026-12-09.

## 1. Use

First user: the Lead of any intent, whose host keeps room, and the teacher, whose lesson session runs on this host.
The real run that proves use: the first `ap-archive upload session-records` from the delivered commit, its
verification, one sampled restore listing, the owner's word, `ap-archive prune`, and then `df -B1 /` reading at
least 23 GiB free with the next line of the disk series explaining the day's change.

## 2. Decision

2.1 One tool, `scripts/ap-archive` (Python 3, standard library only), with three verbs. `plan <class>` reads only and
prints the files, the bytes and the cutoff. `upload <class>` makes one archive. `prune <id> --owner-word <key>`
deletes the local files of one verified archive. The classes are a table in the script, one row a class: name,
roots, the age in days, exclusions and the remote directory. Wave 1 has one row, `session-records` (roots
`/root/.claude/projects` and `/root/.claude/homes`, 14 days). A new class is a reviewed change of that table.

2.2 An upload streams and stages nothing: `tar` of the selected files, `zstd`, `gpg --encrypt --recipient-file` to
the recipient of `backup.json` in a GnuPG home of the run, `rclone rcat` to
`<remote>/<class>-older-<days>d-<UTC stamp>-<12 hex>.tar.zst.gpg`. The selection is by one absolute cutoff time,
written into the record; links are not followed; a file modified after the cutoff is never selected. The manifest
(path, size, mtime in nanoseconds of every file) is the first member of the archive and is kept beside the log,
compressed.

2.3 Verified means: the MD5 and the byte count of the encrypted stream, computed on this host while it is sent,
equal what the remote reports for the object. The record is one JSON line appended to
`/var/lib/agent-platform/archive/log.jsonl`: id, class, cutoff, files, bytes, remote name, md5, sha256, the
recipient's digest and the state (`uploaded`, `verified`, `pruned`). A mismatch leaves `uploaded`, exit 3, and
nothing can be pruned from it.

2.4 A prune is refused unless the record is `verified` and the owner word of `--owner-word`, read with `ont get`,
is `granted`, of class `deletion`, with the target `ap-archive:<class>:<id>`. It deletes a file only when its size
and mtime still equal the manifest's; a changed or newer file stays and is counted. It writes the state `pruned`
with the counts and the bytes freed. The Lead then applies `use_owner_word`. The tool never writes the store.

2.5 The index. Wave 1: the log file is the record, and the Lead reads it. Wave 2: an object type `archive` whose
source is that log, proposed in the form of the skill ontology-engineering (a schema change). The decision "archive
a class" has its data (the class's files and the record), its logic (selection and verification), its action (the
upload) and its security (only ciphertext leaves; the prune is gated by an owner word).

2.6 Retention as a standing rule is not built now. A scheduled delete would need a word a batch (F8). The method
Palantir documents for a recurring effect is an automation whose purpose, data scope, execution identity and
recovery path are stated (palantir/docs/foundry/automate/overview.md:30), that runs as its owner
(palantir/docs/foundry/automate/security.md:21-23) and that expires
(palantir/docs/foundry/automate/muting-pausing-expiration.md:35). That needs rule effects that apply actions, which
lead-event-driven-ops builds; until then every prune takes one word.

2.7 The disk series is repaired first, because criterion "23 GiB with a series that explains growth" is read from
it: a bound a root that fits its size, the roots widened to what F1's walk found, and a line that is written and
exits 0 when every root was measured.

2.8 Unchanged from the accepted policy and left to later waves: the four areas with one remote each, the remaining
copy of one personal area, the writers that still target the old account.

Rejected: a mount of the Drive as working storage (U5); GCS as the archive home (U4); staging the archive on this
disk before the copy (the disk is the scarce resource, and the intent's constraint forbids staging); deleting by
cutoff without a manifest (a file restored later with an old mtime would be deleted unarchived); growing
`backup-store.sh` (it is the store's backup; only its encryption and remote conventions are reused).

Non-goals: any change of the store's backup; any delete without a word; the task-directory class before its
exclusion list is decided (the lesson workspace and the directories under a hold lie in it).

## 3. Invariants, each with its check

- I1. Only ciphertext leaves the host. Check: with a fake `rclone` that keeps its standard input, the first byte
  is an OpenPGP packet tag; with a `gpg` that fails, `rclone` is never called.
- I2. Nothing is staged. Check: after an upload the state directory holds the log and one manifest, and the
  temporary directory of the run is gone.
- I3. A prune deletes only manifest files whose size and mtime are unchanged. Check: a test edits one archived file
  and adds one file with an old mtime; both stay.
- I4. A prune needs a verified record and a granted word with the exact target. Check: one test a refusal (state
  `uploaded`, a word of another class, another target, a used word).
- I5. A mismatch of MD5 or size never becomes `verified`. Check: a fake remote that answers another digest.
- I6. A killed upload changes no local file. Check: the fake `rclone` exits non-zero mid-stream; the selected files
  are unchanged and the log holds no `verified` line.

Crash walk. Killed during the upload: no local change, the remote may hold a partial object whose name the next
`plan` prints. Between `uploaded` and `verified`: `upload --verify <id>` reads the remote again. Between
`verified` and the prune: nothing is lost. During the prune: a second `prune` with the same word continues, counting
files already absent. Between the prune and `use_owner_word`: the log says `pruned`; the Lead applies the use.

## 4. Pull requests in order

Wave 1 (pages written; lifecycle-platform):

1. `duc-archive-spec`: `specs/ap/archive.md` with draft requirements for sections 2.1 to 2.4 and the invariants;
   about 120 lines. Makes the contract citable.
2. `duc-disk-series-roots`: section 2.7; about 80 lines. Makes criterion 1 measurable.
3. `duc-archive-script`: `scripts/ap-archive` and `scripts/test-ap-archive.sh` with fake `rclone` and `gpg`;
   about 450 lines. Makes the first archive possible.

Host steps of the Lead after the merge of 3 (findings of kind note name command, readback and undo):
`duc-host-first-archive` (plan, upload, verify, a restore listing of the archive, the owner's word, prune, `df`)
and `duc-host-restore-drill` (start the drill once more, read its `eval_run`, read the oldest backup's date).

Wave 2 (objectives only; the execution Lead adds the units): `ap deliver` installs `ap-archive` beside `ap` and a
timer runs `upload` only; the classes unit directories, evals, reviews and install binaries; the object type
`archive`; the four areas and their remotes; the task-directory class after its exclusion list; the writers of
the old account. Wave 3: the standing retention rule of 2.6.

## 5. Undo

An upload is undone by deleting its remote object. A merged script is undone by reverting its pull request. A
prune is undone only by a restore from the archive, which needs the key of the secret manager as the drill uses it:
after the first prune, undo is a restore. For that reason the host step lists the archive's members through a
decrypting stream before the owner is asked for the word.

## 6. Open points only the user can decide

1. The word for the first prune, after the verification and the restore listing are shown.
2. After the prune, `ap measure sessions --since` cannot re-read days older than 14 days; the run objects keep
   their measured days. Default: accepted.
3. The exclusion list of the task-directory class. Default: the lesson workspace, every directory under an active
   hold, every directory of an open intent.
4. The ages of the other classes. Default: 14 days after a unit ended; 30 days for evals and reviews; install
   binaries older than the rollback window of `ap deliver`.

## 7. Least sure of

- What `rclone rcat` leaves on the Drive when it is killed, and whether the remote reports an MD5 for every object
  made by `rcat`: the script must be tried against the real remote with a small class before the first real run.
- Whether a stage home older than 14 days is still read by a `resume` of `ap run`: F10 shows no clean-up, not
  that nothing reads them.
- The load of `zstd` and `gpg` on 2 CPUs while a lesson session runs: the upload runs with `nice` and one
  compression thread, and its seconds are unmeasured.
- Failures stop the automation they belong to rather than repeat: Apollo suppresses further work on an entity whose
  plan failed (palantir/docs/apollo/core/plans-and-constraints.md:83); whether a failed upload should block the next
  scheduled one is decided with the timer in wave 2.
