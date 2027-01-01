# Studio's part of the recovery

Status: **blocks 2 and 3 were run with other variable names by a stranger on 2027-01-01, rows, files and orphans right; block 0 and the apt line not tried.**

**Begins** where part 3, step 3 ends: the newest set `studio-data` lies unpacked at `$U/studio-data` (called SSET here; print `"$U/studio-data"` first and type that path into `SSET` below). The key is the one fetched in part 1 of `recover-services.md` and is removed at the end of part 3. **`deploy/install` of studio runs only here**, so it is taken out of part 4. Part 3 must not have moved this set into /var/lib/studio: block 2 stops when files lie there.

**0. A shell of its own, and its names.** Type `bash` first, then this; `exit` at the end. When a block stops, that shell closes: type `bash` and this block again, then the block that stopped. The names are studio's own, so that the `$K` (the key's directory), `$W`, `$U` and `$C` of the host's pages stay as they are. This page neither uses nor removes the key: remove it where recover-services.md says so, and look that nothing of it is left in /dev/shm.
```bash
set -euo pipefail; umask 077
SSET="<directory of the unpacked set>"; SREPO=/root/workspace/platforms/studio; SVAR=/var/lib/studio; SPG=studio-pg
sql() { docker exec "$SPG" psql -X -At -v ON_ERROR_STOP=1 -U studio -d studio -c "$1"; }
```

**1. The program and its empty database.**
```bash
apt-get install -y python3-venv
test -d "$SSET/var/lib/studio/inbox"; ls -l "$SSET/db/studio.pgdump"
[ -d "$SREPO/.git" ] || git clone https://github.com/park-kyungchan/studio "$SREPO"
git -C "$SREPO" fetch origin; git -C "$SREPO" checkout --detach origin/main
( cd "$SREPO" && deploy/install )
```
Read back: the last line is `{"schema": "raw", "status": "ok"}`.

**2. The data.** It stops by itself when any table holds a row or the directory a file.
```bash
ROWS="SELECT coalesce(sum((xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM %I.%I', n.nspname, c.relname), false, true, '')))[1]::text::bigint), 0) FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace WHERE c.relkind = 'r' AND n.nspname NOT IN ('pg_catalog', 'information_schema')"
held=$(sql "$ROWS"); [ "$held" = 0 ] || { echo "STOP: the database holds $held rows"; exit 1; }
[ -z "$(find "$SVAR" -path "$SVAR/pg" -prune -o -path "$SVAR/run" -prune -o -type f -print -quit)" ] || { echo "STOP: $SVAR holds files"; exit 1; }
# the dump is read to its end first; only then the empty schema goes and the dump comes, both or neither
docker exec -i "$SPG" pg_restore --exit-on-error -f - < "$SSET/db/studio.pgdump" > "$SSET/db/studio.sql"
{ echo 'DROP SCHEMA IF EXISTS raw CASCADE;'; cat "$SSET/db/studio.sql"; } | docker exec -i "$SPG" psql -X -q -v ON_ERROR_STOP=1 --single-transaction -U studio -d studio > /dev/null
rm "$SSET/db/studio.sql"
studio init
( cd "$SSET$SVAR" && find . -type d -exec install -d -m 0700 "$SVAR/{}" \; && cp -a . "$SVAR/" )
```

The load prints `NOTICE: drop cascades to ... other objects`: that is the empty schema going, no fault. If it breaks off, mend the cause and run the whole block again: until the load is whole, the database is as it was. If it then says `STOP: the database holds ... rows`, the load was already in: run only `studio init` and the last line (both may be repeated), then block 3.

**3. Read back.** The right numbers come out of the set itself, not out of this page.
```bash
STMP=$(mktemp -d /var/tmp/unpack.XXXXXX)
docker exec -i "$SPG" pg_restore --data-only -f - < "$SSET/db/studio.pgdump" | awk '/^COPY raw[.]/{t=$2;sub(/^raw[.]/,"",t);n=0;on=1;next} on&&$0=="\\."{print t"|"n;on=0;next} on{n++}' | sort > "$STMP/want"
sql "SELECT relname||'|'||(xpath('/row/c/text()', query_to_xml('SELECT count(*) AS c FROM raw.' || quote_ident(relname), false, true, '')))[1]::text FROM pg_class WHERE relnamespace='raw'::regnamespace AND relkind='r'" | sort > "$STMP/got"
cat "$STMP/want"; [ -s "$STMP/want" ] && [ -z "$(comm -23 "$STMP/want" "$STMP/got")" ] && echo "ROWS EQUAL" || echo "ROWS DIFFER"
( cd "$SSET$SVAR" && find . -type f | sort | xargs -r -d '\n' sha256sum ) > "$STMP/files"
( cd "$SVAR" && sha256sum --quiet -c "$STMP/files" ) && echo "FILES EQUAL: $(wc -l < "$STMP/files")" || echo "FILES DIFFER"
studio orphans; rm -r "$STMP"
```
Right when it says `ROWS EQUAL`, `FILES EQUAL` with a number above 0, and `orphans=0`. A table that stands only in the store is newer than the dump and empty.

**Stays off until the end:** nothing has to be kept off today. Studio has no timer, no message, no bill and no service besides its database. The public page is not on this host (GitHub Pages) and holds no data. The page on tailnet port 8448 (/opt/studio-run) is an old build without data; it is not restored. When a service comes, this line changes with it.
