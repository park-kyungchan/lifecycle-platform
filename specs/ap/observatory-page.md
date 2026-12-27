# The page of the observatory: who may open it, and what opening does

`scripts/ap-observatory-page` gives the owner's own devices one page that shows the observatory record (`specs/ap/observatory.md`). Opening the page makes the record new. The page itself, its words and its pictures are not in this repository: they lie in a release directory on the host. Nothing here says how it looks.

It stands behind `tailscale serve`, which ends TLS and adds the login of the caller. The program believes that header only because it answers nobody but tailscaled.

## Requirements

### Who may ask

- R1: `ap-observatory-page serve --socket <path> --release <dir> --record <file> --state <dir> --words <dir> --allow <file>` is one Python 3 file of the standard library. It listens on a Unix socket only (mode 0600, in a directory of mode 0700) and opens no other. Another argument exits 2.
- R2: A connection counts only when the peer (`SO_PEERCRED`) is a process whose `/proc/<pid>/exe` is `/usr/sbin/tailscaled` (`--peer <path>` names another, for tests). Every other connection is closed without a byte of an answer.
- R3: A request needs exactly one header `Tailscale-User-Login`, and its value stands in `logins` of the allow file (`{"logins": [<text>, ...]}`, a regular file of the program's own user, no right for group or others, read again for each request). Else the answer is 403 with an empty body. An allow file that is absent, broken or open to others lets nobody in. No login is ever written to a log, a file or an answer.
- R4: Only `GET` and `HEAD` are answered; another method is 405. A request with a body, a request line over 4,096 bytes, or headers over 16,384 bytes is 400. A connection that is silent for 10 seconds is closed. At most 16 connections are served at once; one more waits.

### What is given

- R5: `/` is `site/index.html` of the release; any other path is the regular file below `site/` with that name, when every part of the path is `^[A-Za-z0-9][A-Za-z0-9._-]*$` and its ending is one of `html`, `js`, `css`, `woff2`, `svg`, `png`; else 404. No link is followed out of the release. `--release` may itself be a link: it is resolved again for each request, so a new release needs no restart.
- R6: Every answer carries `Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self' 'unsafe-inline'; connect-src 'self'; img-src 'self' data: blob:; font-src 'self'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'`, `X-Content-Type-Options: nosniff`, `Referrer-Policy: no-referrer`, `Cross-Origin-Resource-Policy: same-origin`. `Cache-Control` is `no-store` for the two JSON paths, `no-cache` with an `ETag` of the content (and 304) for the others. Text of 1,024 bytes or more is sent with gzip when the caller accepts it.
- R7: `/record.json` is the bytes of the record file. When the record cannot be read, is no JSON object, or its `v` is not in `forms` of `release.json` of the release (`{"forms": [<text>, ...]}`), the last record that could be given is given instead, from a copy in the state directory; without one the answer is 503.
- R8: `/waits.json` is `{"waits": {<id>: <entry>}}` with the entries of R12 whose id stands in `waits` of the record that R7 would give, and no other.

### What opening does

- R9: A `GET` of `/record.json` starts `ap-observatory-record.service` (`systemctl start --no-block`, without a shell) when `made_at` of the record is more than 120 seconds ago, the service does not run, and this program did not start it in the last 60 seconds. It starts nothing else, and no other path starts anything. The answer never waits for that run.
- R10: The answer to `/record.json` says in the header `X-Observatory`: `writing` when the service runs or was just started; else `fresh` when `made_at` is at most 120 seconds ago and the record itself was given; else `resting` when the last start was skipped by a condition of the unit (`Result` `exec-condition`, or `ConditionResult` `no`); else `failed` when `Result` of the service is not `success`, when systemd did not answer within 5 seconds, or when R7 gave the copy; else `fresh`. The state of the unit is read by one `systemctl show`, at most once in 2 seconds.
- R11: The query of `/record.json` may tell how the page is used. Of it only this is kept, and only when it has this form: `w` and `h` (whole numbers from 1 to 20,000), `touch` (`0` or `1`), `ms` (a whole number from 0 to 10,000, or empty), `did` (at most 12 words of `^[a-z]{1,16}$`, parted by dots). A query with `w` and `h` becomes one line `{at, w, h, touch, ms, did}` in `seen.jsonl` of the state directory (mode 0600), at most one in 5 seconds; at 1,000,000 bytes the file is renamed to `seen.jsonl.1`, replacing the one before. Every other query is dropped without a word. Nothing about the caller is written.

### The words of a question

The record names a question by its key only. Its words are written by the Lead who asks, on this host, and are read by the owner on the page alone.

- R12: `ap-observatory-page words put --words <dir>` reads one JSON object from standard input: `id` (a key of a wait, `^[A-Za-z0-9][A-Za-z0-9._:-]{0,199}$`), the texts `title` (at most 120 characters), `short` (40), `what`, `silent` (1,200 each), optional `happened`, `why`, `how`, `holds` (1,200 each), `mark` (40), `to` (a role, `^lead-[a-z0-9-]{1,60}$`), `link` (an address that begins with `https://`), and `answers`: at most 3 of `{label (40), paste (1,200), then (400)}`, at least one unless `link` stands. It writes `<dir>/<id>.json` (0600, the directory 0700, through a temporary file and a rename) with `at`, the time of the clock. Another member, a missing one, a text that is empty or too long, or a control character is refused `invalid_words` with the `field`. `words drop <id> --words <dir>` removes one; `words list --words <dir>` prints the ids with their `at`. Each prints one JSON line and exits 0, or 1 when refused.
- R13: `words put` refuses, and writes nothing, when any text holds: a term of the rosters that `scripts/ap-pupil-terms` keeps (`pupil_term`; read by the same rules by which that script searches, the second list included; when the first roster cannot be read: `roster_unreadable`), a credential by the patterns that this repository already uses to find one (`credential`), an amount of money (a number before `원` or `KRW`, or `₩` or `$` before a number: `money`), an e-mail address or an IPv4 address (`address`). The refusal names the code and the field and never the text that was found.

### The unit

- R14: `deploy/ap-observatory-page.service` runs `serve` all the time (`Restart=on-failure`, `WantedBy=multi-user.target`) with `RuntimeDirectory=observatory-page` (0700), `StateDirectory=agent-platform/observatory-page` (0700), `--socket /run/observatory-page/page.sock`, `--release /opt/observatory/current`, `--record /var/lib/agent-platform/observatory/record.json`, `--words /var/lib/agent-platform/observatory-words`, `--allow /etc/agent-platform/observatory-allow.json`, the confinement lines of `ap-observatory-record.service`, `ProtectSystem=strict`, `ProtectHome=yes`, `RestrictAddressFamilies=AF_UNIX`, `CPUQuota=20%`, `MemoryMax=96M`. It writes only its state directory. A missing release, allow file or record does not end it: the answers are 404, 403 and 503.
- R15: Its log has one line for a start and for each refusal of R2 to R4 (the code and the time, at most one line a second for each code), and none for an answer that was given.

## Not included

- No path that changes anything but R9 and R11. No answer of the owner is taken here: he copies it and types it himself.
- The entry of `tailscale serve` is made by hand; this unit does not touch it.
