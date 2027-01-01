# Census: what nobody owns and what only grows

Purpose: `scripts/ap-census` walks the server once a day, subtracts what a program, `deploy/` or `dpkg` owns, and names every stock of old files that only rises.
It reads only: it deletes, moves, sends and opens nothing, and it names no file below the directories of R2.

## Requirements

- R1: Read-only command and atomic state.
  `ap-census [--json]` prints what it finds and writes nothing anywhere.
  `ap-census pass` also writes `/var/lib/agent-platform/place/census.json` with mode `0600` by writing beside it and renaming.
  `AP_SHELF_ROOT` prefixes every path, as in `scripts/ap-shelf` (`_prefixed`), and `AP_CENSUS_NOW` overrides the current UTC epoch seconds for tests.
- R2: Ownership of direct children.
  Question 1 checks the direct children of `/`, `/root`, `/opt`, `/etc/systemd/system`, `/var/lib`, `/var/lib/agent-platform`, `/var/backups`, `/root/workspace`, and each directory directly in `/root/workspace` except `work`.
  A name is owned when (a) a row of `host/programs.json` has it, or a path below or above it other than one of the listed parents themselves, as `directory`, in `also` or as `at` of a place, or it is the checkout `/root/workspace/platforms/<repository>` of one of its `repositories` (`platforms` itself is then above one, and what lies in it is still asked name by name);
  (b) it is a unit (`.timer`, `.service`, `.path`, `.slice`, `.socket`, also as an instance of a template `name@`), or a `.d` drop-in directory of one, that a file in `deploy/` of this checkout names or carries;
  (c) `dpkg -S` knows the path when queried in batches rather than once per name;
  (d) it is a directory, no symlink, directly in `/root/workspace/archive` whose name `outcome_of` in `scripts/ap_programs.py` matches to a row of `host/programs.json` (`<program>` or `<program>-<outcome>`).
- R3: First day and new names.
  On the first valid pass every unowned name is recorded in `first_day` (path only) and counted in one `first_day` row instead of listed individually.
  On later passes an unowned name that is not in `first_day` becomes a `new` row preserving the day it was first seen (`since`), until it is owned or gone.
  A name in `first_day` that vanishes or becomes owned leaves `first_day`, and if it comes back later it is reported as `new`.
  When `dpkg` does not answer, nothing becomes new: what was known stays, and without a file yet none is written.
- R4: Rising old stock.
  Question 2 performs one `os.scandir` walk of the same roots, `work` included, on one filesystem, following no symlinks and opening no files, counting while walking without keeping a list of all paths in memory.
  It skips every directory below `.git`, `node_modules`, `/proc`, `/sys`, `/dev`, `/run`, `/snap`, `/usr`, `/boot`, and any place with `"ends": "live"`.
  For each directory it counts regular files in the subtree older than 3 days by the later of `mtime` and `ctime`, for today and as of each of the 7 days before.
  A directory rises when its count today is at least 300 above its count 7 days ago.
  Of rising directories it names the deepest, each as a row of its own; a directory above them is named too when at least 300 of its rise lie beside what is named below it, and `rise` then counts only those.
  Four or more folders directly below one directory that held no old file 7 days ago are its dated folders: the directory is named and they are not, unless it is one of the listed parents of R2.
- R5: Program `places` and `ends` rules.
  Any row of `host/programs.json` may hold `places`: the directories outside the homes of that program which hold its data, for the `host` row those of the platform, each with `at` and `ends` (`live`, `log`, `owner`, or `<program>, <n> days`), and for `log` also `reason` (text) and `limit_mb` (number).
  Validation refuses a row without `at` or `ends`, a `log` row without `reason` and `limit_mb`, the same `at` twice, in one row of the table or in two, and an `at` that is not absolute.
  A `live` place is not walked, so nothing below it is named; nor is anything below a place of a program whose `data` is `pupils` or `owner` (R7).
  Of the places of those programs only `/var/lib/studio` is `live`; the others are `owner`: walked and counted like every other directory, and written as the place alone when their old files rise.
  A `log` place is excluded from rising counts and is named only as `over_limit` when its size exceeds `limit_mb` (1048576 bytes per MB), with `why` saying so.
  A place with another `ends` is still named when it rises, with `why` stating that this end removed too little.
- R6: Retention of rising rows.
  A pass with something in `unread` takes nothing off: every earlier row that it does not find again, and every name of `first_day`, stays as it was, its path cut by the tables of today; paths that are written alike since then become one row with the earliest `since` and the highest count.
  A `rises` row once named stays, even when its rise stops, until its count of old files is at least 20% below the highest count seen for it, or an accepted `log` or `live` place takes it.
- R7: Output format, privacy, unread entries and corrupt state.
  Each row holds `kind` (`new`, `rises`, `first_day`, or `over_limit`), `path`, `program` (longest matching row, else `null`), `ends` (or `null`), `files`, `rise`, `mb`, `since` (first day named) and `why`.
  The file holds `at`, `unread`, `first_day` and `rows` (plus `peaks` to remember the highest count seen per rising path).
  Every written or printed path is cut at what is private: the `directory`, `also`, `at` and checkout of a program whose `data` is `pupils` or `owner`;
  its finished work `archive/<program>` and `archive/<program>-*`, written as `archive/<program>`;
  a path that `host/private-copy.json` copies, below `/var/lib` the first directory of it except below `/var/lib/agent-platform`, where the entry stays whole;
  and a name that begins with `-`, as session records spell a working directory, with all below it.
  Directories that are so written as one path are counted together and once: `files`, `rise`, `mb` and the highest count of its row are the sums over all that lies in them, also when the directory of that path rises itself; here this goes before the `rise` of R4.
  A directory above them is named only for what lies beside that sum, and `program` and `ends` are found by the true path.
  When either table cannot be read nothing is written.
  Any character outside printable ASCII, and a backslash, is written as its Python escape (`unicode_escape`), so no two names are written as one.
  A directory that cannot be listed, or not to its end, goes to `unread` (after the same cut and escape) without ending the walk; a directory that vanishes during the walk is no fault.
  `pass` exits `1` when `unread` is non-empty or when an existing `census.json` cannot be read as a valid census file (one wrong value is enough);
  in the second case the old file is kept as `census.json.unread`, once the new one is ready and not before, and `unread` says so without making a new first day silently.
- R8: Scheduled run.
  `deploy/ap-place.service` runs `scripts/ap-census pass` before `ap-place` as `ExecStartPre=-`, for 900 seconds at most: a pass that fails or hangs does not keep `ap-place` from running, and no stop limit of the unit changes.
  The unit sets `MemoryHigh` below `MemoryMax`, so that the names of files which the kernel caches during the walk are let go in time: a process killed for memory ends the whole unit, `ap-place` included, whatever the `-` says.
  A pass that failed shows in `unread` of its file, or in an `at` that is more than a day old.

## Not included

- Deleting, moving, compressing, or sending any file, or opening any file inside the walked roots.
- Adding a separate timer or service unit.
