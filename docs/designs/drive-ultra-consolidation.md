# DESIGN: the Ultra Drive as the first off-host home (drive-ultra-consolidation)

Design Lead: Fable, session 6c6bcf42, 2026-12-11, named by request act-rq-d2464b0e. Intent
`drive-ultra-consolidation`, amended on 2026-12-11 and confirmed by request act-rq-bc947e5f (11:37Z). Entry mode:
design_first. Tier: High (deploy, deletion of host data). Revision 4: section 9 answers a second evaluation and
holds wherever it differs from an earlier section. Revision 3: the user's decision of 12:33Z on the class
`task-dirs` (2.7, 6) and the measured rebuildable directories (2.7.1). Revision 2 followed one adversarial evaluation
by a reviewer of
another model family (gemini-4-carbon-high, verdict unsound: 5 blocking, 1 major and 1 minor finding on this intent;
section 8 answers each, and every finding acted on was first verified in the code). Execution is a later wave of an
Opus Lead in a session of its own (request act-rq-e9457fa6). Corpus pinned by `ci/corpus-pin.txt`. Palantir's
documentation decides method; a talk says what a team did and decides nothing. A statement marked (inferred) is the
design Lead's reasoning; (estimate) is a number not yet measured. This record names no person, account or private
folder: areas are named by their number.

## 0. Verified facts (read 2026-12-11 between 11:02Z and 11:48Z; lifecycle-platform c8209510, store work@38)

Measures:

- F1. Free space on `/`: 21.14 GiB at 2026-12-10T03:32Z and 17.47 GiB at 2026-12-11T03:32Z (the two samples of
  `/var/lib/agent-platform/measure/disk.jsonl`), 16.65 GiB at 11:33Z (`df -B1 /`). The floor the intent names is
  23 GiB (that day's figure; the one in force stands in `docs/storage-policy.md`, Retention). The series' `top_dirs` explain 0.69 of the 3.67 GiB the disk lost in that day. A walk of `/` at 11:29Z
  finds 5.13 GiB of files written in the last 24 hours; the largest part is the store directory with its hourly
  backups (1.26 GiB).
- F2. Local bytes by class (walk at 11:33Z, GiB): task directories under `/root/workspace/work` with no open intent
  21.70 in 68 directories, of which 12.89 in 41 directories untouched for over 7 days; files older than 14 days
  under the session trees 6.85 by apparent size (`/root/.claude/projects` 4.55 in 9,334 files, `/root/.claude/homes`
  2.30 in 96,599 files of 1,388 stage homes; 7.07 by allocated blocks, the figure of the intent's note); unit
  directories of ended units 1.42; evals older than 14 days 1.02; reviews older than 14 days 0.29;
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
- F6. `scripts/ap-disk-series` exits 1 when one `du` passes its bound (`--timeout`, default `DEFAULT_DU_TIMEOUT` 60
  seconds, line 38; the exit, line 287). Its five roots hold `/tmp/claude-0`, not `/tmp`. Its unit file sets
  `CPUQuota=15%` and `TimeoutStartSec=360`. It ended failed on 2026-12-10 and 2026-12-11 after writing its line; the
  finding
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
- F11. `ci/test_skips.py` copies `check` into a scratch repository and stands in for three named scripts of
  `scripts/` (lines 254 to 255): a script test added to `check` must be added there too.
- F12. A stage home holds more than records: per home the directories `backups`, `cache`, `plugins`, `projects`,
  `session-env`, `sessions` and `shell-snapshots` (listing of 11:42Z), and a resumed look needs its session's home.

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

Departures: the first upload and the first prune are host steps of the execution Lead, recorded as findings, and
not a unit's page as U6 and U7 put it: a unit without a repository whose effect is on the host cannot pass `ready`
(finding lo-effect-unit-store-check). Wave 1 writes into the existing flat directory `vps-session-records-enc`; the
four areas of U3 come with the area unit of wave 2, which moves it. U4 replaces two answers of 2026-12-10 ("machine
bulk goes to GCS", "nothing is moved there to fill
space"). Criterion "active use" asks that each archive is recorded in the store; wave 1 records it in a host log and
the store object follows in wave 2 (section 2.5). Criterion "restore points and a drill" was written with the
baseline "no drill record": F5 corrects it, one drill passed on 2026-12-09.

## 1. Use

First user: the Lead of any intent, whose host keeps room, and the teacher, whose lesson session runs on this host.
The real run that proves use: the first `ap-archive upload session-records` from the delivered commit, its
verification, one sampled restore listing, the owner's word, `ap-archive prune`, and then `df -B1 /` reading at
least 23 GiB free with the next line of the disk series explaining the day's change.

## 2. Decision

2.1 One tool, `scripts/ap-archive` (Python 3, standard library only). Its verbs: `plan <class>` reads the host only
and prints the sessions, the bytes and the cutoff; `upload <class>` makes one archive; `check-restore <id>` proves
it can be read back; `prune <id> --owner-word <key>` deletes the local files of one archive; `close <id>` finishes
a prune that was cut. Every verb but `plan` holds one lock file of the state directory for its whole run, as
`backup-store.sh` holds its own.

2.2 The class of wave 1, `session-records`, selects whole sessions, never single files (F12). A session is a record
file `<id>.jsonl` with the directory `<id>` beside it, under a project directory of `/root/.claude/projects` or of
`/root/.claude/homes/<home>/projects`. It is selected only when every file of it is older than one absolute cutoff
(now minus 14 days), written into the record. Nothing else of a stage home is read: no sign-in, setting, cache or
plugin file. Links are not followed. Whole stage homes are a later class, after the rule of F12 is read against the
store's running and resumable reviews.

2.3 An upload streams and stages nothing: `tar` of the selection with the manifest as first member, `zstd`,
`gpg --encrypt --recipient-file` to the recipient of `backup.json` in a GnuPG home of the run, `rclone rcat` to
`<remote>:<directory>/<class>-older-<days>d-<UTC stamp>-<12 hex>.tar.zst.gpg`. A line of state `uploading` is
written before the stream starts. The state becomes `uploaded` only when every process of the stream ended 0,
`tar` included: a file that changed while it was read fails the upload. It becomes `verified` only when the remote
directory lists exactly one object of that name and its MD5 and byte count equal those computed on this host while
the stream was sent; the object's remote id is written into the record. Two objects of one name, or a mismatch,
leave `uploaded` and exit 3.

2.4 `check-restore <id> --key-file <path>` reads the remote object back through `gpg --decrypt` with a key file
the Lead placed under `/dev/shm` as `restore-drill.sh` does, lists the archive's members and compares every name
and size with the manifest. It writes nothing to disk but the state `restorable`. The tool never fetches a key.

2.5 A prune is refused unless the record is `restorable` and the owner word of `--owner-word`, read with
`ont get`, is `granted`, of class `deletion`, with a target equal, byte for byte, to `ap-archive:<class>:<id>`.
It deletes a file only when, read again directly before the delete, its size and mtime equal the manifest's; a
changed or newer file stays and is counted. After the last delete it writes `pruned` with its counts and applies
`use_owner_word` itself, with the role the Lead runs it under, and then writes `closed`. Cut between the two, the
record says `pruned` and `close <id>` applies the use: the store's action log holds the deletion with its target.

2.6 The record. One JSON line a state change in `/var/lib/agent-platform/archive/log.jsonl` and the manifest beside
it. Wave 2 makes it an object type `archive` whose source is that log, proposed in the form of the skill
ontology-engineering. The decision "archive a class" has its data (the sessions and the record), its logic
(selection, verification, restore check), its action (upload, prune) and its security (only ciphertext leaves; the
prune is gated by an owner word whose use the store records).

2.7 Room. `session-records` frees at most 6.85 GiB, and less by sessions than by files: with 16.59 GiB free at
12:19Z and a disk that lost 3.67 GiB the day before, it alone does not hold the floor. The second class,
after wave 1 (unit `duc-task-dirs`, section 9.5), is `task-dirs`: a directory of `/root/workspace/work` with no open intent, untouched for over 7 days, not on the
exclusion list (12.89 GiB in 41 directories before exclusions). The user decided the list on 2026-12-11T12:33Z
(section 6). The class
selects a directory whole or not at all. It never selects: `edu-lessons`; the directory an open intent names
(`ont search intent`, every status but met and retired); the directory of the intent of a unit under an active
hold; a directory with a file newer than the cutoff; a directory that holds the working directory of a running
process (`/proc/*/cwd`). A store answer that is not qualified refuses the class. Directories named `target`,
`node_modules` and `.venv` are never uploaded: the manifest lists each as one row `rebuildable` with its bytes,
and the prune removes it without a comparison. A worktree's commits live in its repository, not in the directory:
the archive holds the files and the uncommitted changes, and after a prune the Lead runs `git worktree prune` in
the repositories the manifest names. The class is added by a unit after `duc-archive-script` has merged; its page
is written then, against that code.

2.7.1 Rebuildable directories now. Measured 2026-12-11T12:41Z: `target`, `node_modules` and `.venv` hold 7.40 GiB
in 44 directories of `/root/workspace/work` outside `edu-lessons`, none with a file newer than 3 days (`target`
alone 6.72 GiB with the platforms' checkouts). Removing them needs no archive and is undone by a build; with
16.59 GiB free it reaches the floor by itself. It is a deletion in other sessions' worktrees: it waits for the
user's word naming it, and is asked as a question of the interview.

2.8 Retention as a standing rule is not built now. A scheduled delete would need a word a batch (F8). The method
Palantir documents for a recurring effect is an automation whose purpose, data scope, execution identity and
recovery path are stated (palantir/docs/foundry/automate/overview.md:30), that runs as its owner
(palantir/docs/foundry/automate/security.md:21-23) and that expires
(palantir/docs/foundry/automate/muting-pausing-expiration.md:35). That needs rule effects that apply actions, which
lead-event-driven-ops builds; until then every prune takes one word.

2.9 The disk series is repaired first, because criterion 1 is read from it: `/tmp` in place of `/tmp/claude-0`,
the roots widened to what F1's walk found without one root inside another, a default bound a root and a start
bound of the unit file that hold on this host under its CPU quota, and the existing option `--timeout` kept.
Criterion 1's check reads the roots' totals; its stored wording names `top_dirs` and is reworded at the next
amendment of the intent.

Rejected: a mount of the Drive as working storage (U5); GCS as the archive home (U4); staging the archive on this
disk; selecting single files by age (it guts a session that is still resumable); deleting by cutoff without a
manifest; calling an archive verified from its ciphertext alone; growing `backup-store.sh`.

Non-goals: any change of the store's backup; any delete without a word; whole stage homes in wave 1.

## 3. Invariants, each with its check

- I1. Only ciphertext leaves the host. Check: with a fake `rclone` that keeps its standard input, the first byte
  is an OpenPGP packet tag; with a `gpg` that fails, the record never reaches `uploaded`.
- I2. Nothing is staged. Check: after an upload the state directory holds the lock, the log and one manifest.
- I3. A session is selected whole or not at all, and no file outside a session is read. Check: a tree with one new
  file inside an old session, and a home with a sign-in file: neither is in the manifest.
- I4. A prune needs a restorable record and a granted word with the exact target, and deletes only manifest files
  unchanged at the moment of the delete. Check: one test a refusal, and a test that edits one file and adds one
  with an old mtime.
- I5. `verified` needs every process of the stream ended 0, one remote object of the name, and equal MD5 and size.
  Check: a `tar` that exits 1, a remote that lists two objects, a remote that answers another digest.
- I6. Two runs never write the log at once. Check: a second verb started while the lock is held exits 2, `busy`.
- I7. A prune that was cut is finished by `close` and uses the word once. Check: kill after `pruned`; `close`
  applies `use_owner_word` once; a second `close` changes nothing.

Crash walk. Killed during the upload: the log says `uploading`, no local change; the remote may hold a partial
object, which the next `upload` of the class lists and names before it starts and which makes `verified`
impossible for that name. Between `uploaded` and `verified`: `upload --verify <id>` reads the remote again.
Between `verified` and `restorable`, and between `restorable` and the prune: nothing is lost. During the prune: a
second `prune` with the same word continues, counting files already absent. Between `pruned` and `closed`: I7.

## 4. Pull requests in order

Wave 1 (pages written; lifecycle-platform):

1. `duc-archive-spec`: `specs/ap/archive.md` with draft requirements for sections 2.1 to 2.6 and the invariants;
   about 160 lines.
2. `duc-disk-series-roots`: section 2.9; about 100 lines. Makes criterion 1 measurable.
3. `duc-archive-script`: `scripts/ap-archive` and `scripts/test-ap-archive.sh` with fake `rclone`, `gpg` and
   `ont`; about 480 lines.

Host steps of the Lead after the merge of 3 (findings of kind note name command, readback and undo):
`duc-host-first-archive` (a trial against the real remote with a small root, then plan, upload, verify,
check-restore, the owner's word, prune, `df`) and `duc-host-restore-drill`.

Then, objectives only, added by the execution Lead: the class `task-dirs` after the user's list (2.7);
`ap deliver` installs `ap-archive` beside `ap` and a timer runs `upload` only; the classes stage homes, unit
directories, evals, reviews and install binaries; the object type `archive`; the four areas and their remotes,
which move `vps-session-records-enc`; the writers of the old account. Last: the standing rule of 2.8.

## 5. Undo

An upload is undone by deleting its remote object. A merged script is undone by reverting its pull request. A
prune is undone only by a restore from the archive, with the key of the secret manager; `check-restore` proves
that path for every archive before its prune can run.

## 6. Open points only the user can decide

1. The exclusion list of the class `task-dirs`: decided 2026-12-11T12:33Z, the default (the lesson workspace,
   every directory under an active hold, every directory of an open intent, the directory of a running session);
   section 2.7 states how each is read.
2. The word for each prune, after its record shows `restorable`.
3. After a prune, `ap measure sessions --since` cannot re-read days older than 14 days; the run objects keep
   their measured days. Default: accepted.
4. The ages of the later classes. Default: 14 days after a unit ended; 30 days for evals and reviews; install
   binaries older than the rollback window of `ap deliver`.

## 7. Least sure of

- What `rclone rcat` leaves on the Drive when it is killed, and whether the remote reports an MD5 for every object
  made by `rcat`: the host step tries the tool against the real remote with a small root first.
- The share of the 6.85 GiB that lies in whole old sessions: unmeasured until `plan` runs.
- The load of `zstd` and `gpg` on 2 CPUs while a lesson session runs: one thread, `nice`; its seconds are
  unmeasured.
- The time between this record and the first prune: the disk loses room each day, and the units of wave 1 take
  a review and a delivery each. If free space nears 10 GiB first, the Lead asks the user for a word on one
  named deletion by hand.
- Failures stop the automation they belong to rather than repeat: Apollo suppresses further work on an entity whose
  plan failed (palantir/docs/apollo/core/plans-and-constraints.md:83); whether a failed upload blocks the next
  scheduled one is decided with the timer.

## 8. The evaluation of revision 1 and what changed

Reviewer: gemini-4-carbon-high through `ap run`, 2026-12-11, with a rubric it derived from the corpus; verdict
unsound. Its report is kept with the host's review reports as `fable-e2e-carbon-20261211.md`.

- Blocking, the script test would break `ci/test_skips.py` (F11): verified. The file joins the write set.
- Blocking, a prune without proof of restore, a stream that can end short, two remote objects of one name, a
  `plan` said to read the remote: taken (2.3, 2.4, I5; the crash walk).
- Blocking, single files by age gut resumable sessions and sweep other files of a home (F12): verified. Whole
  sessions, records only (2.2, I3).
- Blocking, no lock, a gap before the delete, the word's use outside the tool: taken (2.1, 2.5, I6, I7). The
  report's claim that the target was matched as a substring does not stand in revision 1: it was an exact target.
- Blocking, the disk-series page (F6): verified for `/tmp/claude-0`, the existing `--timeout` and the start bound;
  its claim that `deploy/README.md` was missing from the write set does not stand.
- Major, the first prune leaves about half a GiB over the floor: verified by arithmetic. The class `task-dirs`
  joins wave 1 after the user's list (2.7).
- Departures it named (host steps, the flat directory): now named in section 0.
- Not taken: three "wrong facts" the report quoted from this record do not stand in it (timers of a README, counts
  of schema types, files of `host/`). The record in the store from wave 1: the use of the owner word is in the
  store's log from the first prune (2.5); the object type stays in wave 2.

## 9. Revision 4: the second evaluation and what changed

Reviewer: gemini-4-carbon-high through `ap run`, 2026-12-11T13:07Z to 13:30Z, on revision 3, the six pages and the
handover; verdict unsound (8 blocking, 5 major, 1 minor over both intents). Its report is kept with the host's review
reports as `fable-e2e-carbon-20261211b.md`. Every point below was verified in the code or the store before it was
taken.

- 9.1 The use of the word. A role is a claim in the request of an apply, and `ONT_ROLE` is refused in a Lead's
  environment (`specs/ap/roles.md` R3, R6). So `prune` and `close` take `--client`, `--agent` and `--session`, and
  apply `use_owner_word` with the claim `role` `lead`, the request id `<id>-use-word`, and `ONT_ROLE` removed from
  that call. The store's refusal for a word of another class is `word_other_act`; the tool's own refusal has that name.
- 9.2 Proof of restore. The manifest holds the SHA-256 of every file. `check-restore` compares name, size and SHA-256
  of every member. A verb `restore <id> --into <dir> --key-file <path>` extracts into an empty directory, refuses a
  member that is absolute, holds `..` or is a link, and compares each SHA-256: it is the check of the criterion on
  restore points.
- 9.3 Upload. It lists the remote first; a record left `uploading` becomes `abandoned` with the name of its remote
  object; the tool deletes nothing on the remote, and the Lead names such an object to the user. `upload --verify`
  serves a record in state `uploaded` only.
- 9.4 Prune also keeps a file some process holds open, and counts it.
- 9.5 Two units build the tool: `duc-archive-script` (plan, upload, verify, check-restore; it deletes nothing) and
  then `duc-archive-prune` (restore, prune, close). Wave 1 is `duc-disk-series-roots`, `duc-archive-spec`,
  `duc-archive-script`, `duc-archive-prune`; the first real upload can run before the prune unit merges.
- 9.6 The class `task-dirs` (2.7), further. A directory is selected only when no intent that is neither met nor
  retired names it, a directory above it or one below it. Every active hold is resolved to directories: that of its
  subject intent, that of the intent of its subject unit, and any path of the work directory its effect names; `plan`
  lists a hold it could not resolve, and the Lead decides before any upload. A directory is not selected when a session
  record whose working directory lies in it is newer than the cutoff: a paused session has no process. A directory
  named `target`, `node_modules` or `.venv` is `rebuildable` only when `git check-ignore` says so in its worktree;
  a tracked directory of that name is archived like any other. Before the prune of a directory that holds a worktree,
  every commit of that worktree that no branch and no remote ref of its repository reaches joins the archive as a
  `git bundle`: `git worktree prune` would leave a detached head's commits to the collector.
- 9.7 Rebuildable directories by hand (2.7.1) are removed only when each is ignored by Git or outside a Git tree, has
  no file newer than 3 days, is the working directory or holds an open file of no process, and no check holds the
  host's build lock at that moment. The user's word naming the act lifts, for those paths alone, the rule that a
  session does not touch another session's worktree.
- 9.8 Room. The readback of the first prune is `df`, not 23 GiB: `session-records` alone does not reach the floor
  (2.7). The floor needs 9.7 or the class `task-dirs`.
- 9.9 A departure, named and kept: in wave 1 the archive's record is a host log and not an object of the store. The
  reviewer asks for the object type first. It stays in wave 2 because a schema change is of the High tier and the disk
  does not wait; from the first prune the store holds the owner word, its target and its use. When the type lands, an
  earlier archive is recorded by one action from its log line: a record made late, not a history of actions.
- 9.10 A risk that stays open: the host's credential for the Drive can delete remote objects, and after a prune the
  archive is the only copy. It is named in each question that asks the user for a prune's word, until the unit of the
  areas gives the archive a remote that cannot delete.
- 9.11 Facts corrected: F4's lines; the first host step no longer promises the floor.

Not taken, with the reason: that criteria were lost when intents were retired (the two criteria of
cicd-merge-lifecycle it names had passed and that intent is not retired; lead-event-driven-ops and verified-ops-facts
received their criteria in round 6; the Academy moves are in the retire reasons); that the host step omitted
`check-restore` (the packet held a stale copy; the finding in the store had it).

## 10. Revision 5: the areas and their remotes (execution Lead, 2026-12-11)

Written after the user's sign-in of the dedicated OAuth client (request act-rq-0fd8cff0, 16:29Z). Facts read 16:22Z
to 16:33Z: the remote `gdrive-ultra` (scope `drive`) lists the Ultra root with nine folders and no area; the store
backups and the archive write through `gdrive-lifecycle` (scope `drive.file`), named by the member `remote` of
`/etc/agent-platform/backup.json`, a host file no unit installs (`host/scripts/install-etc.sh` installs
`policy.json` alone); the Academy uploader writes through `gdrive-academy` by a folder id; an archive record holds
the path of its object (`specs/ap/archive.md` R31) and its `remote_id`.

- 10.1 Folders. The Ultra root holds four areas: `00-system`, `10-academy`, `20-engineering`, `30-personal`.
  `00-backups` and the three `vps-*` folders go to `00-system`; `01-학원` to `10-academy`; `02-온톨로지` to
  `20-engineering`; `03-기타` and `06-가족` to `30-personal`; `05-교회` moves only after its paused copy has
  ended and been checked (finding duc-reminder-05-copy-paused). A move is a server-side directory move of one
  remote: ids stay, so the uploader's folder id keeps working. Undo: the move back.
- 10.2 Remotes. One remote an area, `gdrive-<area>` (`gdrive-00-system`, ...), of type `alias` whose `remote` is
  `gdrive-ultra:<area>`: every area remote goes through the one dedicated client of `gdrive-ultra`, and no token or
  client secret is copied into a second section. A host step of the Lead writes them with `rclone config create`.
  Undo: `rclone config delete <name>`.
- 10.3 Writers, as applied 2026-12-11T16:35Z to 17:02Z. The writer remote `gdrive-lifecycle` (scope `drive.file`,
  its own client) gets `root_folder_id` of `00-system`, a folder that client made: `backup.json` keeps
  `gdrive-lifecycle:vps-store-backup-enc`, every archive record keeps its path, and no unit changes a writer.
  `drive.file` lets that remote reach only what its client made, so it cannot delete the other areas (9.10
  narrowed for the writers). The Academy uploader keeps its folder id, which a move does not change. The old
  account's remote is only read.
- 10.4 Order, as run. Folders of the areas, then `00-system` made again by the writer's client, the four system
  folders moved into it, `root_folder_id` set (`rclone config update` of a drive remote starts a browser
  sign-in and waits: the value was written before the wait, and the Lead ended the waiting process), then the
  other folders. Readback: file counts equal before and after each move (78, 3, 5, 40; 513, 63, 4, 65); the
  17:00Z backup written to the new place; the restore drill passed on it at 17:02Z; the root lists the four
  areas and `05-교회`, which waits for its copy.
- 10.5 The policy. `docs/storage-policy.md` (unit `duc-areas-policy`): the decision table (Drive, GCS, the VPS,
  nowhere), the areas, the remote of each, and the retention of each class; Leads read it before a new writer.
- 10.6 Risk. `gdrive-ultra` and its area aliases (scope `drive`) can delete any object of the Drive; they are
  used by the Lead for moves and reads, by no timer; the trash keeps a deleted object 30
  days. 9.10 stays open: a remote that cannot delete is not possible with Drive scopes; the protection is the
  encrypted copy count (the store backups keep 24 and 30 daily) and the restore drill.
- 10.7 Departures, named. (a) The intent's constraint asked that the move of `vps-store-backup-enc` come with a pull
  request changing `backup.json`; the folders moved by a host step and `root_folder_id` of `gdrive-lifecycle` lives
  only in the host's rclone configuration: a host rebuilt from the repository writes `vps-*-enc` at the Drive root
  until that setting is made again. `docs/storage-policy.md` and `deploy/README.md` (section on the store's backup)
  state it. (b) The policy criterion asks that every writer target its own area remote; the writers keep
  `gdrive-lifecycle`, whose root is `00-system`, because its scope `drive.file` cannot delete the other areas.
- 10.8 The removal of rebuildable directories is no longer by hand after duc-task-dirs: its verb
  `prune-rebuildable` plans a manifest with an id, takes a word whose target is `ap-archive:rebuildable:<id>`
  (the 300 bytes of a target cannot name the directories), refuses a path outside that manifest, holds the build
  lock and re-checks each directory; R41 loses `[draft]` saying so. The removal of 2026-12-11T15:12Z was the last by
  a script of the Lead (finding duc-rebuildable-removed-20261211).

