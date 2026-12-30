# Shelf: read-only plan for data leaving this host for Drive

`scripts/ap-shelf` reads the row table `scripts/ap-shelf.json` and classifies every unit of rarely used data as allowed to leave (`go: true`, reason `ok`) or staying (`go: false`, first failing reason).
This first part implements only `plan`; it never writes, moves, hashes, uploads, or deletes.

## Table

`scripts/ap-shelf.json` holds `rows`, each with `name`, `units` (`helium`, `claude`, `runs`, `work`, `dumps`), and `idle_days`.
Setting `AP_SHELF_ROOT` prefixes every absolute root and host configuration path for isolated tests.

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
