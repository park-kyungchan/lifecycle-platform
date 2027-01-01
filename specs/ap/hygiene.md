# Hygiene: leftover directories under `/tmp`

A program of this platform that makes a directory under `/tmp` removes it when it ends. A killed call leaves it behind. `systemd-tmpfiles`, which the host already runs each day, takes its contents; no program of this repository walks `/tmp`.

## Requirements

- R1: `deploy/tmpfiles.d/agent-platform-runs.conf`, which `scripts/install-ap.sh` installs, holds one `e` line with the age `7d` (or `1d` for `ap-academy-rehearse-*`, which holds a full copy of the pupils' store, and `ap-rehearsal.*`, about 59 MB a run) for each name prefix of a directory that this repository itself makes under `/tmp`.
  A prefix starts with `ap-` or is `check-skips.`, and a source file of the repository holds it; a shared prefix such as `tmp.*` never has a line, so no path of another program is matched.
  The contents of a matched directory go once every time stamp of them is older than the age; the emptied directory stays until the next start of the host clears `/tmp`.

## Not included

- No package cache, build directory or task directory is removed by age (`plan-rebuildable` and `prune-rebuildable` were retired, `specs/ap/archive.md` R41).
