# The count across the wall between the two academies

Purpose: every agent of this host runs as root, so only an order keeps the pupils of one academy out of the directories of the other.
`scripts/ap-wall-count` shows each night whether the order held: it counts the full names of one academy in the directories of the other, and prints numbers only.

## Requirements

- R1: What is searched where.
  The names of Studio (`roster-studio.json`) are searched in the homes and places of the program `academy`, the names of the academy (`roster.json` and `roster-lms.json`) in the homes of the program `studio`;
  the lists are those of `scripts/ap-pupil-terms`, the directories those of `host/programs.json`.
  The places of Studio, `/var/lib/studio`, are never read, and the answer says so in `not_read`; the unit cannot open that directory at all.
  The archive, `/root/workspace/archive`, where the finished work of both programs lies, is not searched either, and stands in `not_read` too.
  No database is asked: a name in a row of PostgreSQL is not found.
- R2: What counts.
  A full name is a value of a list with at least three Hangul syllables; a name that stands in the lists of both academies does not count, and the answer gives the number of such names.
  A name is found in the name of a file or directory and in the bytes of a file, composed or decomposed, or in the `\uXXXX` escapes of JSON;
  one of `roster.json` anywhere, one of another list only where no Hangul syllable stands before it.
  Where one listed name begins with another, the longer one is tried first and counts alone;
  in decomposed text a name is also found in one that is not listed and only adds a final consonant to its last syllable.
  No link is followed, and `.git`, `node_modules`, `.venv`, `target` and `__pycache__` are left out.
  A name in a picture or in a packed file (a PDF, a spreadsheet, an archive) is not found, nor is one of two syllables.
- R3: The answer.
  One line of JSON: for each of `studio_in_academy` and `academy_in_studio` the numbers `files` (files and directories with a name), `names` (different names), `pairs` (a name in a file) and `by` (files for each directory of the table), then `at` (the time of the count), `accepted`, `rose` and `ok`.
  It never holds a name or the path of a file. `last.json` in `/var/lib/agent-platform/private/wall-count` (`0600` in `0700`, written beside it and renamed) keeps the numbers of the last whole count.
- R4: The judgement.
  A side rises when one of its three numbers is above the accepted one; without an accepted count every number above 0 is a rise.
  Exit status 0: no rise; 1: a rise; 2: no whole count (`fault`: a list, the table or the state that cannot be read, a list without a full name, a directory of the table that is missing or cannot be read, or the time of `--budget` used up), and then `last.json` stays as it was.
  A file that vanishes during the count is no fault.
- R5: How a count is accepted.
  `scripts/ap-wall-count accept --at <time>` takes the last whole count as the accepted one (`accepted.json`) and prints it; nothing else changes the accepted count, neither up nor down.
  `<time>` is the `at` of the answer that was looked at. Without it (`time_missing`), or when the last count has another (`time_differs`), nothing is accepted: the answer gives the last count as `last` and exit status 2, so that no count is accepted unseen.
  Whoever runs it has looked at the files first: `scripts/ap-wall-count --paths` counts by hand and names them on stderr, with every term of the lists masked, the longest first. After a clean-up it is run again, so that the lower count holds.
- R6: The nightly run and the finding.
  `deploy/ap-wall-count.timer` starts `deploy/ap-wall-count.service` at 20:30 UTC, after the nightly copies, in `night.slice`, with idle I/O, 512 MB of memory and one hour at most.
  A run that ends 1 or 2 fails the unit, for which `ap watch` opens the one finding `failed ap-wall-count.service` (`specs/ap/watch.md` R11), whose evidence holds the exit status and no count; it stays one finding while the count stays high, and closes after the next run that ends 0.

## Not included

- Deleting, moving or changing any file that holds a name.
- Records of talks, papers of runs and scratch, which belong to no academy.
- The archive (R1).
