# Shelf: plan, put, find, get, and pass for data leaving this host for Drive

`scripts/ap-shelf` reads the row table `scripts/ap-shelf.json`, classifies every unit of rarely used data as allowed to leave (`go: true`, reason `ok`) or staying (`go: false`, first failing reason), moves proved units to Google Drive, searches saved cards, restores units, and runs bounded passes.
This specification covers Part 1 (`plan`) and Part 2 (`put`, `find`, `get`, `pass`).

## Table

`scripts/ap-shelf.json` holds `rows`, each with `name`, `units` (`helium`, `claude`, `runs`, `work`, `dumps`), and `idle_days`; the rows `helium`, `claude` and `runs` also have `protected_days` (R25).
Setting `AP_SHELF_ROOT` prefixes every absolute root and host configuration path for isolated tests.
Setting `AP_SHELF_STATE` overrides the state directory (default `/var/lib/agent-platform/shelf`, mode `0700`: `lock`, append-only `cards.jsonl` mode `0600`, and `STOP`).

## Requirements

- R1: `scripts/ap-shelf.json` lists rows with `name`, `units`, and `idle_days` (`helium` 1, `claude` 3, `runs` 7, `work` 7, `dumps` 2), and with `protected_days` equal to `idle_days` for `helium`, `claude` and `runs` only;
  a table with any other member, with `protected_days` on another kind of row, or with a value that is no whole number of days or is below `idle_days`, is refused.
- R2: `plan` discovers whole units for each row kind: `helium` conversations under `/root/.agy-accounts` and `/root/.gemini/antigravity-cli`;
  `claude` sessions under `/root/.claude/projects` and `/root/.codex/sessions` (never under a directory named `homes`);
  `runs` entries under `evals/intake`, closed `units` (never `_base`), `reviews` (never `reviews/kept`), and superseded `corpus-releases` (never `current`/`previous`), skipping `evals/*/cases`, `host-cases.json`, and `gate-mol*`;
  `work` directories under `/root/workspace/work` and `/root/workspace/archive`;
  and `dumps` matching `ap-pg-YYYYMMDDTHHMMSSZ.dump` excluding the newest three and those from the last day.
- R3: Gate rule 1 (`path`) rejects any unit part that is a symlink, lies outside or equals its row root, crosses to another filesystem, cannot be stat'd, is not a regular file/directory, has a regular file with more than one hard link (`st_nlink != 1`), or has an invalid `conversations/<sid>` symlink.
- R4: Gate rule 2 (`used`) rejects any unit whose newest `mtime` or `ctime` across all entries (directories and symlinks included) is younger than `idle_days`.
- R5: Gate rule 3 (`open`, or `proc` when `/proc` is unreadable) rejects any unit with a file held open or memory-mapped by a process, a process working directory inside it, an active Antigravity, Claude, or Codex session ID on a running process command line, a Claude session ID registered in `/root/.claude/sessions/*.json` (key `sessionId`, whether its process is seen or not;
  an unreadable or unparseable file there keeps the whole `claude` row with reason `proc`), a busy corpus/dump lock, or an unfinished non-empty `-wal` log.
- R6: Gate rule 4 (`named`) rejects any unit whose path (or path prefix) is named in a systemd unit or timer, cron file, `/root/.claude/settings.json`, or a symlink in `/usr/local/bin` or `/root/.local/bin`, or when any existing source cannot be read.
- R7: Gate rule 5 (`protected`) rejects, except where R25 lets it go, any unit with a protected word (`edu`, `phone`, `acad`, `academy`, `education`, `studio`, `music`, `private`, `art`, and `student`, `pupil`, `lesson`, `roster`, `dailytest`, `alimtalk`, each also with a trailing `s`) in any path inside it, in the remotes or config of any repository inside it, or in a session's working directories;
  or with a directory named `real` (any case, any depth), or a session or run that worked in or below one (its `cwd`, its address, the name of its Claude project directory);
  or matching `held-paths.json` or `protected-worktrees.json`, by its own path or by a directory it worked in (the second no longer once R25 lets it go);
  or when `held-paths.json` names more than 200 paths (then every unit stays, and stderr says `held_paths_over_limit` with both numbers);
  or when those files or a session's metadata cannot be read.
- R8: Gate rule 6 (`store`) rejects any unit matched by an active hold, unresolved hold, or open intent or unit in the store, or when the store cannot be read.
- R9: Gate rule 7 (`git`) rejects any unit containing a repository (normal, bare, or linked worktree), clean or not; a work directory without a repository may go although its files are not on GitHub, because Drive holds them then (`docs/storage-policy.md`).
- R10: Gate rule 8 (`keyfile`) rejects any unit containing a non-directory entry matching `scripts/ap-private-copy:27-32, 76-78` (`CRED`, `CRED_NAMES`, `CRED_DIRS`: `.env`, `.env.*`, `*.env`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.kdbx`, `*.jks`, `*.cred`, `*.credentials`, `*.secret`, `*.secrets`, `*.token`, `id_rsa`, `id_ed25519`, `id_ecdsa`, `id_dsa`, `.netrc`, `.npmrc`, `.pypirc`, `.git-credentials`, `rclone.conf`, `auth.json`, `token.json`, `tokens.json`, `credentials`, and `(^|[._-])(credentials?|secrets?|service[-_]account|tokens?|cookies?|password)([._-].*)?\.(json|ya?ml|toml|ini|conf|txt)`), `credentials*`, `service-account*.json`, `token*.json`, or anything below a directory named `.ssh` or `.gnupg`.
- R11: `ap-shelf plan [--row NAME] [--json]` writes nothing to disk, hashes no file content, and emits either per-row summary plus top 10 go and stay units, or one JSON object per line with `row`, `paths`, `bytes`, `files`, `newest` (UTC), `go`, and `reason`;
  the summary of a row with `protected_days` also counts the units at least that old that still stay, by reason, with `protected by a listed path` for those that an entry of `held-paths.json` or `protected-worktrees.json` holds by their own path and nothing else of R7 holds, and the units that go by R25.
- R12: In `runs` and `work`, gate rule 5 (`protected`) also reads `cwd` from every `*.run.json` (top-level key) and every `*.jsonl` (same reader as `claude`) and rejects the unit when `_cwd_protected_cached` (a protected word, a repository's remote, `/root/workspace/private`, a directory named `real`), `held-paths.json`, or `protected-worktrees.json` matches;
  a file without a `cwd` does not block, an unreadable or unparseable `*.run.json` or unreadable `*.jsonl` blocks, and a closed unit whose intent's directory is protected stays;
  in `runs`, what only a word or a list says of such a directory yields to R25, in `work` never.
- R13: State under `AP_SHELF_STATE` (default `/var/lib/agent-platform/shelf`, mode `0700`) holds `lock` (`flock` exclusive, one writer), `cards.jsonl` (mode `0600`, append-only, fsync'd, last line per `id` wins;
  partial write on disk-full is truncated back), `cards.torn`, `cards.sent` (byte size of the last backed-up `cards.jsonl`), and `STOP`;
  every reader ignores a torn last line (no trailing newline) and warns on stderr, while a writer under the lock mends it before its first append (appending `\n` if it parses as a card, else truncating it off into `cards.torn`);
  a bad non-last line is skipped with a warning by `find` and `get`, and fails `put` and `pass` with `cards_invalid` (and summary id reading never turns an unreadable file into empty lists);
  `main()` sets `umask 077` and installs handlers for `SIGTERM`, `SIGINT`, and `SIGHUP` (unless ignored) that raise `SystemExit(128 + n)` so ephemeral key material and GnuPG homes in `/dev/shm` are cleaned up;
  each `ap-shelf-prove.*` and `ap-shelf.*` directory in the shm base is held by an uninherited `flock` on an open directory descriptor of its owner, and `put --apply`, `pass`, and `get` first sweep only unlocked directories (stopping their `gpg-agent` first) left by a killed run;
  there is no waiting period between upload and local delete, and extended attributes and ACLs are not kept.
- R14: `ap-shelf put (<path>... | --row NAME) [--limit-bytes N] [--by-mtime] [--apply]` previews without `--apply`;
  with `--apply` it takes the lock first, sweeps stale shm dirs, mends any torn `cards.jsonl` tail, recovers state, runs `_backup_cards` if grown, and for `--row` keeps the quiet hours (04 to 13 UTC) at the start and before each group (explicit paths do not);
  before each group is listed, and again after its proof and before the first rename, it loads store state, held paths, protected worktrees, named paths, `/proc`, and Claude sessions anew, discovers the row anew, looks up each unit by its paths (leaving out gone or changed ones), and re-runs the gate (a unit no longer `go` stays with its reason while the others go on);
  every entry (`file`, `dir`, `link`) is listed sorted with `mode`, `uid`, `gid`, `mtime_ns`, `size`, `link_target`, and file `sha256`, rejecting any other entry type;
  explicit paths fail immediately on initial not-`go` (exit 2) or list/upload/proof error;
  `--row` checks `STOP` before each group, leaves out any unit whose list cannot be made (counting its reason while the others of the group go), continues to the next group after a group upload/proof failure (stopping after 3 consecutive failures), backs up `cards.jsonl` after every 10 groups and at the end, and emits one JSON summary line with `units`, `bytes`, `results`, `reasons`, `both`, `deleting`, and `aside` ids.
- R15: `--by-mtime` applies only to manual `put` and makes reason `used` read only the newest `mtime` (ignoring `ctime`), except for a unit whose path stands in a card with state `gone` (fetched back), where `ctime` still counts;
  every other gate reason still runs, the age of R25 is counted from `mtime` and `ctime` all the same, and `pass` rejects `--by-mtime`.
- R16: `put` cards state `sending` (`id` = `<row>-<YYYYMMDDTHHMMSSZ>-<16 hex of list hash>`), refuses to reuse any existing card `id` (`card_exists`) or overwrite any existing remote object (`object_exists`) before uploading, streams PAX tar (entry list first as `.shelf-list.jsonl`) through `zstd` and `gpg` to `<remote>:shelf/<obj_id>.tar.zst.gpg` using `ap-archive`'s settings, rclone, and gpg helpers, reads it back decrypting in memory via `fetch_prove_key` and `read_back`, verifies every entry and hash, and cards `proved` with remote object `ID`, `Size`, and `md5`.
- R17: After `proved`, `put` cards `aside` with old and new paths, renames each part to `<dir>/.shelf-<id>-<n>` using `renameat2(RENAME_NOREPLACE)` and fsyncs parent directories, then re-checks that no process holds any aside part open, mapped, or as `cwd`, that the entry list is unchanged (excluding `ctime`) with no extra entry, and that the Drive object keeps its `ID`, `Size`, and `md5`;
  any mismatch renames back with `RENAME_NOREPLACE` (`stayed`), or leaves both and cards `both` (exit 3) if the old path is taken.
- R18: Once the aside re-check passes, `put` cards `deleting`, removes the aside parts without following symlinks, and cards `gone`.
- R19: At the start of `put --apply` and `pass` (not `get`), under lock: cards in `aside` are renamed back and carded `stayed` (or `both` if the old path is taken);
  cards in `deleting` re-verify the Drive object (`ID`, `Size`, `md5`) before finishing deletion and carding `gone`;
  cards in `sending` or `proved` are carded `abandoned` while keeping any Drive object untouched.
- R20: `ap-shelf find <words>... [--all] [--json]` returns cards whose `id`, old paths (including directory names), or `first_line` (first user text for Claude/Codex, first `USER_INPUT` text `content` in `<brain dir>/.system_generated/logs/transcript.jsonl` reading at most 200 lines and skipping bad lines for Helium, first heading of `START.md` or `README.md` for directories, max 160 chars;
  empty for a unit that goes by R25) contain all words, printing each card's state;
  cards in state `abandoned` or `stayed` are shown only with `--all`, newest first, at most 20 items plus the count of remaining matches.
- R21: `ap-shelf get <id> [--into DIR | --back]` takes no lock and does no recovery (only sweeping unlocked stale shm dirs and reading `cards.jsonl` and Drive), works for every card with `object_id`, refuses `--back` with `busy` while the last state is `sending`, `proved`, `aside`, or `deleting`, downloads, decrypts in memory, validates the manifest and every member hash while writing (refusing absolute paths, `..`, or members below any symlink), restores owner (`fchown` before `fchmod` for files so setuid/setgid survive), mode, `mtime_ns`, and symlinks;
  `--into` (default `/root/workspace/restored/<id>`) and `--back` refuse if any destination already exists.
- R22: `ap-shelf pass` exits 0 immediately with one line during UTC hours 04 to 13, when `STOP` exists, or when `lock` is held;
  otherwise it sweeps stale shm dirs, mends any torn `cards.jsonl` tail, recovers state, plans, moves oldest newest-write units first up to 10,000,000,000 bytes per UTC day or 5,000 s (passing over any unit over the remaining budget with reason `budget` without ending the run, and sending one unit over the daily limit alone on a day nothing went yet), checks `STOP` and UTC hour before each unit, refreshes store state, held paths, protected worktrees, named paths, `/proc`, Claude sessions, and row discovery before each group is listed and again after proof before the first rename, leaves out any unit that is gone, changed, no longer `go`, or whose list cannot be made (counting its reason while the others in the group go), stops after 3 consecutive failures, groups up to 200 units or 1,000,000,000 bytes of one row per object (each with its own card and steps e to g), backs up `cards.jsonl` compressed with `zstd` before `gpg` to `shelf/cards/<date>.zst.gpg` without overwriting (at start if grown beyond `cards.sent`, after every 10 groups, and at end;
  any failure including listing counts as `cards_backup_failed` and exits 3), and prints one JSON summary line (`free_before`, `free_after`, `units`, `bytes`, `reasons`, `both`, `deleting`, `aside`).
- R23: No stdout or stderr output contains a key, a passphrase, or any session line except a card's `first_line` in `find`, and nothing is ever deleted or overwritten on Drive.
- R24: `deploy/ap-shelf.timer` starts `deploy/ap-shelf.service` daily at 19:50 UTC, outside the hours in which R22 moves nothing and after the nightly copies;
  the service runs `ap-shelf pass` and no other verb, in `night.slice`, names no path that is data of a row (R6 would keep it), and ends after 14,400 seconds at the latest, so before 04:00 UTC when it starts on time;
  a start that the timer catches up after a boot may come later: then R22 begins no group from 04:00 to 13:00 UTC, and one already in hand is finished;
  what may leave, how it is proved and when it is deleted here stay R3 to R22, and a unit left half moved by a stop is settled by the next pass (R19).
- R25: In a row with `protected_days`, a unit goes once its newest write (R4, `mtime` and `ctime`, also with `--by-mtime`) is at least `protected_days` old, by the same way as every other unit (R14 to R18): encrypted, read back, every hash compared, then deleted here, when nothing holds it but
  (a) a protected word, in a path inside it, in a directory it worked in, or in the remotes or config of a repository there;
  or (b) an entry of `held-paths.json` or `protected-worktrees.json` that matches only a directory it worked in: a `cwd` of its session or run, an address of its conversation, the name of its Claude project directory, the directory of its closed unit's intent.
  Both are loosenings of R7 and R12 that rest on the owner's words of 2026-12-31 (below): the talk is no worktree and not the directory, and neither is touched when it goes.
  Every other reason still holds it, among them all the rest of R7: an entry of either list at, above or below one of the unit's own paths;
  a directory named `real` inside it, or one that it worked in or below;
  a place below `/root/workspace/private`, also by `cwd` or by the name of its Claude project directory;
  lists or metadata that cannot be read, or a held list over its limit;
  a session that names no working directory.
  A project directory's name writes `/` and `-` alike, so `...-real-x` and `-root-workspace-private-x` stay whichever they mean;
  a superseded release below `corpus-releases` is neither a talk nor a paper of a run: R25 does not apply to it, and a word in it holds it for good;
  the card of a unit that goes by R25 keeps no first line, because such a talk may begin with a pupil's name and `find` prints the card;
  the row `work` has no such day.

## Why a talk leaves with the idle days of its row, and why Claude Code keeps 365

The owner decided on 2026-12-31 at 08:23Z that records of talks and papers of runs leave this server and that Drive keeps them for good (request `act-rq-783d1309f84c3fbbd381b11a0b64e4c3`): "Drive는 계속 보관해야지? 서버쪽만 30일" (Drive must keep on holding it, right? Only the server side 30 days).
At 10:26:11Z, half a minute after he had approved the pull request that brought `protected_days` with its 30 (#1362, request `act-rq-5489e59809e4e4fcdd15c7109f9de9df`), he shortened the stay on this server: "서버 보관 기간 1~7일만 하자."
(Let us keep it on the server for 1 to 7 days only; request `act-rq-75ef9bc3262060a3c7067524feb7d348`).
The idle days of the three rows, 1, 3 and 7, lie in that span. That his sentence also covers the talks which a protected word or a listed directory holds is our reading of it, not his words.
The two lists name most directories of the academy, of Studio and of the phone, so without (b) of R25 nearly every talk of that work would stay here for ever.
The lists hold everything else as before: the row `work`, `ap-archive` and `ap-place`.
`cleanupPeriodDays` in Claude Code's settings stays 365 all the same: Claude Code deletes old sessions at a start without asking whether a copy exists, so with a short number it would delete what no copy holds yet (a unit held back by a held path, a hold or a failed pass).
Only the shelf deletes here, and only after its proof.
Nothing on Drive ends (R23), so these records last as long as the key that opens them: a private key in Google Secret Manager (`DEFAULT_KEY_SECRET` and `DEFAULT_KEY_PROJECT` in `scripts/ap-shelf`).
