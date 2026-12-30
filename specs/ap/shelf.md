# Shelf: plan, put, find, get, and pass for data leaving this host for Drive

`scripts/ap-shelf` reads the row table `scripts/ap-shelf.json`, classifies every unit of rarely used data as allowed to leave (`go: true`, reason `ok`) or staying (`go: false`, first failing reason), moves proved units to Google Drive, searches saved cards, restores units, and runs bounded passes.
This specification covers Part 1 (`plan`) and Part 2 (`put`, `find`, `get`, `pass`).

## Table

`scripts/ap-shelf.json` holds `rows`, each with `name`, `units` (`helium`, `claude`, `runs`, `work`, `dumps`), and `idle_days`.
Setting `AP_SHELF_ROOT` prefixes every absolute root and host configuration path for isolated tests.
Setting `AP_SHELF_STATE` overrides the state directory (default `/var/lib/agent-platform/shelf`, mode `0700`: `lock`, append-only `cards.jsonl` mode `0600`, and `STOP`).

## Requirements

- R1: `scripts/ap-shelf.json` lists rows with `name`, `units`, and `idle_days` only (`helium` 1, `claude` 3, `runs` 7, `work` 7, `dumps` 2).
- R2: `plan` discovers whole units for each row kind: `helium` conversations under `/root/.agy-accounts` and `/root/.gemini/antigravity-cli`;
  `claude` sessions under `/root/.claude/projects` and `/root/.codex/sessions` (never under a directory named `homes`);
  `runs` entries under `evals/intake`, closed `units` (never `_base`), `reviews` (never `reviews/kept`), and superseded `corpus-releases` (never `current`/`previous`), skipping `evals/*/cases`, `host-cases.json`, and `gate-mol*`;
  `work` directories under `/root/workspace/work` and `/root/workspace/archive`;
  and `dumps` matching `ap-pg-YYYYMMDDTHHMMSSZ.dump` excluding the newest three and those from the last day.
- R3: Gate rule 1 (`path`) rejects any unit part that is a symlink, lies outside or equals its row root, crosses to another filesystem, cannot be stat'd, is not a regular file/directory, has a regular file with more than one hard link (`st_nlink != 1`), or has an invalid `conversations/<sid>` symlink.
- R4: Gate rule 2 (`used`) rejects any unit whose newest `mtime` or `ctime` across all entries (directories and symlinks included) is younger than `idle_days`.
- R5: Gate rule 3 (`open`, or `proc` when `/proc` is unreadable) rejects any unit with a file held open or memory-mapped by a process, a process working directory inside it, an active Antigravity, Claude, or Codex session ID on a running process command line, a busy corpus/dump lock, or an unfinished non-empty `-wal` log.
- R6: Gate rule 4 (`named`) rejects any unit whose path (or path prefix) is named in a systemd unit or timer, cron file, `/root/.claude/settings.json`, or a symlink in `/usr/local/bin` or `/root/.local/bin`, or when any existing source cannot be read.
- R7: Gate rule 5 (`protected`) rejects any unit with a protected word (`edu`, `phone`, `acad`, `academy`, `education`, `studio`, `music`, `private`, `art`, and `student`, `pupil`, `lesson`, `roster`, `dailytest`, `alimtalk`, each also with a trailing `s`) in any path inside it, in the remotes or config of any repository inside it, or in a session's working directories;
  or matching `held-paths.json` or `protected-worktrees.json`;
  or when those files or a session's metadata cannot be read.
- R8: Gate rule 6 (`store`) rejects any unit matched by an active hold, unresolved hold, or open intent or unit in the store, or when the store cannot be read.
- R9: Gate rule 7 (`git`) rejects any unit containing a repository (normal, bare, or linked worktree), clean or not; a work directory without a repository may go although its files are not on GitHub, because Drive holds them then (`docs/storage-policy.md`).
- R10: Gate rule 8 (`keyfile`) rejects any unit containing a non-directory entry matching `scripts/ap-private-copy:27-32, 76-78` (`CRED`, `CRED_NAMES`, `CRED_DIRS`: `.env`, `.env.*`, `*.env`, `*.pem`, `*.key`, `*.p12`, `*.pfx`, `*.kdbx`, `*.jks`, `*.cred`, `*.credentials`, `*.secret`, `*.secrets`, `*.token`, `id_rsa`, `id_ed25519`, `id_ecdsa`, `id_dsa`, `.netrc`, `.npmrc`, `.pypirc`, `.git-credentials`, `rclone.conf`, `auth.json`, `token.json`, `tokens.json`, `credentials`, and `(^|[._-])(credentials?|secrets?|service[-_]account|tokens?|cookies?|password)([._-].*)?\.(json|ya?ml|toml|ini|conf|txt)`), `credentials*`, `service-account*.json`, `token*.json`, or anything below a directory named `.ssh` or `.gnupg`.
- R11: `ap-shelf plan [--row NAME] [--json]` writes nothing to disk, hashes no file content, and emits either per-row summary plus top 10 go and stay units, or one JSON object per line with `row`, `paths`, `bytes`, `files`, `newest` (UTC), `go`, and `reason`.
- R12: In `runs` and `work`, gate rule 5 (`protected`) also reads `cwd` from every `*.run.json` (top-level key) and every `*.jsonl` (same reader as `claude`) and rejects the unit when `_cwd_protected_cached`, `held-paths.json`, or `protected-worktrees.json` matches;
  a file without a `cwd` does not block, an unreadable or unparseable `*.run.json` or unreadable `*.jsonl` blocks, and a closed unit whose intent's directory is protected stays.
- R13: State under `AP_SHELF_STATE` (default `/var/lib/agent-platform/shelf`, mode `0700`) holds `lock` (`flock` exclusive, one writer), `cards.jsonl` (mode `0600`, append-only, fsync'd, last line per `id` wins;
  partial write on disk-full is truncated back), and `STOP`;
  `main()` sets `umask 077` and installs handlers for `SIGTERM`, `SIGINT`, and `SIGHUP` (unless ignored) that raise `SystemExit(128 + n)` so ephemeral key material and GnuPG homes in `/dev/shm` are cleaned up;
  there is no waiting period between upload and local delete.
- R14: `ap-shelf put (<path>... | --row NAME) [--limit-bytes N] [--by-mtime] [--apply]` previews without `--apply`;
  with `--apply` it rescans processes before each group's gate and lists every entry (`file`, `dir`, `link`) sorted with `mode`, `uid`, `gid`, `mtime_ns`, `size`, `link_target`, and file `sha256`, rejecting any other entry type;
  explicit paths fail immediately on not-`go` (exit 2) or list/upload/proof error;
  `--row` checks `STOP` before each group, leaves out any unit that is no longer `go` or whose list cannot be made (counting its reason while the others of the group go), continues to the next group after a group upload/proof failure (stopping after 3 consecutive failures), and emits one JSON summary line with `units`, `bytes`, `results`, `reasons`, `both`, and `deleting` ids.
- R15: `--by-mtime` applies only to manual `put` and makes reason `used` read only the newest `mtime` (ignoring `ctime`); every other gate reason still runs, and `pass` rejects `--by-mtime`.
- R16: `put` cards state `sending` (`id` = `<row>-<YYYYMMDDTHHMMSSZ>-<16 hex of list hash>`), refuses to reuse any existing card `id` (`card_exists`) or overwrite any existing remote object (`object_exists`) before uploading, streams PAX tar (entry list first as `.shelf-list.jsonl`) through `zstd` and `gpg` to `<remote>:shelf/<obj_id>.tar.zst.gpg` using `ap-archive`'s settings, rclone, and gpg helpers, reads it back decrypting in memory via `fetch_prove_key` and `read_back`, verifies every entry and hash, and cards `proved` with remote object `ID`, `Size`, and `md5`.
- R17: After `proved`, `put` cards `aside` with old and new paths, renames each part to `<dir>/.shelf-<id>-<n>` using `renameat2(RENAME_NOREPLACE)` and fsyncs parent directories, then re-checks that no process holds any aside part open, mapped, or as `cwd`, that the entry list is unchanged (excluding `ctime`) with no extra entry, and that the Drive object keeps its `ID`, `Size`, and `md5`;
  any mismatch renames back with `RENAME_NOREPLACE` (`stayed`), or leaves both and cards `both` (exit 3) if the old path is taken.
- R18: Once the aside re-check passes, `put` cards `deleting`, removes the aside parts without following symlinks, and cards `gone`.
- R19: At the start of `put --apply` and `pass` (not `get`), under lock: cards in `aside` are renamed back and carded `stayed` (or `both` if the old path is taken);
  cards in `deleting` re-verify the Drive object (`ID`, `Size`, `md5`) before finishing deletion and carding `gone`;
  cards in `sending` or `proved` are carded `abandoned` while keeping any Drive object untouched.
- R20: `ap-shelf find <words>... [--all] [--json]` returns cards whose `id`, old paths (including directory names), or `first_line` (first user text for Claude/Codex, first `USER_INPUT` text `content` in `<brain dir>/.system_generated/logs/transcript.jsonl` reading at most 200 lines and skipping bad lines for Helium, first heading of `START.md` or `README.md` for directories, max 160 chars) contain all words, printing each card's state;
  cards in state `abandoned` or `stayed` are shown only with `--all`, newest first, at most 20 items plus the count of remaining matches.
- R21: `ap-shelf get <id> [--into DIR | --back]` takes no lock and does no recovery (only reading `cards.jsonl` and Drive), works for every card with `object_id`, refuses `--back` with `busy` while the last state is `sending`, `proved`, `aside`, or `deleting`, downloads, decrypts in memory, validates the manifest and every member hash while writing (refusing absolute paths, `..`, or members below any symlink), restores owner, mode, `mtime_ns`, and symlinks;
  `--into` (default `/root/workspace/restored/<id>`) and `--back` refuse if any destination already exists.
- R22: `ap-shelf pass` exits 0 immediately with one line during UTC hours 04 to 13, when `STOP` exists, or when `lock` is held;
  otherwise it plans, moves oldest newest-write units first up to 10,000,000,000 bytes per UTC day or 5,000 s, checks `STOP` and UTC hour before each unit, rescans processes before each group's gate, leaves out any unit that is no longer `go` or whose list cannot be made (counting its reason while the others in the group go), stops after 3 consecutive failures, groups up to 200 units or 1,000,000,000 bytes of one row per object (each with its own card and steps e to g), backs up `cards.jsonl` encrypted to `shelf/cards/<date>.gpg` without overwriting, and prints one JSON summary line (`free_before`, `free_after`, `units`, `bytes`, `reasons`, `both`, `deleting`).
- R23: No stdout or stderr output contains a key, a passphrase, or any session line except a card's `first_line` in `find`, and nothing is ever deleted or overwritten on Drive.
