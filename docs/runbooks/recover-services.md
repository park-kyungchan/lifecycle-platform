# Recover the services (step 14 of recover-host.md)

Status: **followed by a stranger on 2027-01-01 on an empty machine with invented stores; the delivery of step 14 was refused; the real sizes and parts 1 to 6 as a whole still not shown.** Bare machine only, after step 13. Put the time beside each part.

## 1. Before anything is enabled

- The old host is off, and the newest `pg-hot-*` on the remote is the one that step 13 wrote.
- What happened after the dump is missing in the store: compare `git log --merges --since=<stamp of the dump>` of each repository with `ap merge status`. A merge that the store still calls queued but `main` already holds is withdrawn (`ap merge withdraw`) before the train wakes.
- Fetch the backup key into its own 0700 directory for parts 2 and 3: `K=$(umask 077; mktemp -d /dev/shm/key.XXXXXX); mkdir -m 700 "$K/g"; gcloud secrets versions access latest --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46 | GNUPGHOME="$K/g" gpg --batch --no-tty --import`

## 2. The Academy store

Make `W=$(umask 077; mktemp -d /dev/shm/r.XXXXXX)` (step 10 removed the old one), then fetch, decrypt with `GNUPGHOME="${K:?}/g"` and verify as in steps 4-5, with `B=gdrive-lifecycle:vps-academy-backup-enc` and `pg-academy-` in place of `pg-hot-`, to `"${W:?}/f.tar"`. Then:

```bash
( set -euo pipefail; cd /root/workspace/platforms/lifecycle-platform; A=/var/lib/ontology-platform/academy; test ! -e "$A/backend.json"
  python3 -I -B scripts/ap-pg private-create
  python3 -I -B scripts/ap-pg restore --file "$W/f.tar" --database academy --into academy
  python3 -I -B scripts/recover-counts "$W/f.tar" academy
  install -d -m 700 "$A"
  printf '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"academy","user":"academy_engine","domains":[{"name":"academy_memory","pg_schema":"academy_memory"}]}\n' > "$A/backend.json"; chmod 600 "$A/backend.json"
  python3 -I -B scripts/ap-pg private-check )
```

`$A/roles.json` is in no repository and no copy; write it from `deploy/roles.json` and install the backup config:
```bash
( cd /root/workspace/platforms/lifecycle-platform; A=/var/lib/ontology-platform/academy; python3 -I -B -c 'import json,sys; d=json.load(open(sys.argv[1])); d["principals"]["uid:0"]=sorted(set(d["principals"]["uid:0"])|{"attest_verifier","academy_runner"}); open(sys.argv[2],"w").write(json.dumps(d)+"\n")' deploy/roles.json "$A/roles.json" && chmod 644 "$A/roles.json" && install -m 644 host/etc/agent-platform/backup-academy.json /etc/agent-platform/ )
```

Read back: the block says `equal` and `"ok":true`. It counts the tables of `academy` itself against the dump's own counts, before the marker stands, because a function called through `ont` adds a row to `fn_calls`. At `DIFFERS`, or when the dump holds no `academy.counts.json`, the block stops and writes no marker: stop and give the Lead the two counts. The newer dump stays on the remote. Whether it holds after all, or the next older one is taken, is the Lead's decision; `ap-pg restore` wants an empty database, so for another dump the Lead first drops `academy`, which holds this failed copy alone: `docker exec --user postgres ap-pg psql -U postgres -c 'DROP DATABASE academy WITH (FORCE)'`. If the Lead decides that the dump holds, do not repeat `ap-pg restore` (nor rerun the block, since `ap-pg restore` refuses a filled database). From `/root/workspace/platforms/lifecycle-platform` with `A=/var/lib/ontology-platform/academy`, run the block's last three commands in order: `install -d -m 700 "$A"`, the `printf` that writes `"$A/backend.json"` with `chmod 600 "$A/backend.json"`, and `python3 -I -B scripts/ap-pg private-check`.

## 3. Work, private rows and host settings

1. `host-state/` was unpacked before step 12 (`recover-host.md`, the command under step 14). Put back by `RESTORE.txt` (keeping the mode each line of `RESTORE.txt` names) what it lists for `/etc/agent-platform` (`deliver.json` from here, not from `deploy/`: the two differ), `/etc/host-firewall.d`, `held-paths.json` and the drop-ins; not the two `backend.json`, which step 8 and part 2 wrote, and not `/etc/gitconfig` (part 5). Then clone the repositories that `checkouts` in `deliver.json` names, and those of `host/programs.json`: to `/root/workspace/platforms/<name>` from `https://github.com/park-kyungchan/<name>`, except `lifecycle-corpus`, which goes to `/root/workspace/external/reference-docs` (the private ones need `gh` sign-in first).
2. Make one 0700 directory for every unpacked archive of part 3: `U=$(umask 077; mktemp -d /var/tmp/unpack.XXXXXX)`. The work lies in `live-copy.tar.gz` beside `extract/`: unpack it whole into `"${U:?}/live-copy"` (`mkdir -m 700 "${U:?}/live-copy"`) and follow steps 2 to 4 of `RESTORE.txt` (`work/`, `archive/`, `bundles/`, `EQUAL.txt`; "below `<dest>`" in step 4 is the directory ABOVE the copied one).
3. The private copies, `vps-private-copy-enc`: for each set the newest `<set>-<stamp>.tar.zst.gpg` (the sets: `copy` in `host/private-copy.json`, each private program of `host/programs.json`, and `open-refused` when present). Unpack each set into `"${U:?}/<set>"` (`mkdir -m 700 "${U:?}/<set>"`): `( set -euo pipefail; umask 077; GNUPGHOME="${K:?}/g" gpg -d | zstd -d | tar --no-same-owner -x -C "${U:?}/<set>" )`; the paths inside are those below `/`, except databases, which lie in `db/<file name>`. `databases` of the set in `host/private-copy.json` names their place: the entry whose last path part is the file name for SQLite, and `postgres:<container>/<user>/<database>` for `db/<database>.pgdump` (`pg_restore`). Do not move `studio-data` here: follow `docs/runbooks/restore-studio.md` with `SSET` set to the path of `"${U:?}/studio-data"`. Look, then move; `learning` has its only history here. Service owners are set at the end of part 4.
4. Host settings of `host/deployments/`: slices, cron, update hour, firewall (`nft -c -f` first; it includes `/etc/host-firewall.d/tailnet.nft`). The SSH files and the login path are the owner's, with a second session open.
5. `gcloud`, `tailscale`, `bun`, Node, `nftables`, `bubblewrap`, `adb` and `cryptsetup` are not in step 1.
6. Corpus vectors: in no hot dump. `docs/runbooks/ap-pg.md`, "The first use", builds them from a served release of `lifecycle-corpus`.
7. **Remove the key and every unpacked archive.** These are private rows; part 3 is not done until this block succeeds:
```bash
for d in /dev/shm/key.*/g /dev/shm/r.*/g /dev/shm/lc-key.*/g; do [ -d "$d" ] && GNUPGHOME="$d" gpgconf --kill gpg-agent 2>/dev/null || true; done
rm -rf -- /dev/shm/key.* /dev/shm/r.* /dev/shm/lc-key.* /var/tmp/unpack.* /var/tmp/lc-restore.*
left=$(for p in '/dev/shm/key.*' '/dev/shm/r.*' '/dev/shm/lc-key.*' '/var/tmp/unpack.*' '/var/tmp/lc-restore.*'; do compgen -G "$p" || true; done); [ -z "$left" ] || { printf 'LEFT BEHIND:\n%s\n' "$left" >&2; false; }
```

## 4. The programs

Each by its own installer, effects off: `scripts/gang-a-install` and `scripts/install-edu-ops.sh` of academy-tools, `deploy/install.sh` of learning, `tools/install_host.sh` and `tools/install_agent.sh` of phone-harness-workspace, the observatory release of kcpalantir-dashboard, the LINE gateway from the set `small`. What acts on people (the teacher's runner, the LINE gateway, the phone) is switched on last, one by one, with group E and by its own installer, after the owner has seen its page or a test message; write each into the store, because the check of part 6 does not name these units. Then `tailscale serve` for each page and the funnel for `/line/webhook` and `/line/media` alone.

After the installers create the service users, set the non-root owners (`academy-mcp` is uid and gid 10000; all else stays root's):
```bash
if getent passwd academy-mcp >/dev/null; then chown -R academy-mcp:academy-mcp /var/lib/academy-gated-writes /var/lib/academy-read/edu-ops; fi
if getent passwd learn-page >/dev/null; then chown -R learn-page:learn-page /var/lib/learn-backend-arch; chown -R root:learn-page /var/lib/learn-tutor; fi
if getent passwd phoneagent >/dev/null; then chown -R phoneagent:phoneagent /var/lib/phoneagent; fi
if getent passwd phoneworker >/dev/null; then chown -R phoneworker:phoneworker /var/lib/phoneworker; fi
```

## 5. The timers, group by group

The files first, nothing enabled; a unit whose file is there is never enabled by a delivery, so every line below is needed:

```bash
( set -euo pipefail; cd /root/workspace/platforms/lifecycle-platform; install -m 644 deploy/*.service deploy/*.timer /etc/systemd/system/; systemctl daemon-reload )
```

`systemctl enable --now` one group, read its journal, then the next:

| Group | Units | Only when |
| --- | --- | --- |
| A, this host alone | `ap-pg-dump-hot`, `ap-pg-dump`, `ap-load-series`, `ap-observatory-record`, `ap-measure-sessions`, `ap-pupil-terms`, `ap-wall-count` | part 2 is read back |
| B, writes backups | `ont-backup`, `ont-backup-academy` | the old host is off |
| C, reads outside | `ap-watch`, `ap-watch-settings`, `ap-quota-feed`, `ap-credit-feed`, `ap-bypass-audit`, `ap-pupil-texts`, `ap-record-triage`, `ap-pc-memory`, `ap-restore-drill`, `ap-restore-drill-academy` | step 12 is done |
| D, copies and removes files | `ap-live-copy`, `ap-private-copy`, `ap-shelf`, `ap-disk-series`, `ap-storage-check`, `ap-disk-auto-prune`, `ap-place` | part 3 is whole: a copy of a half-empty host would be the newest one (`ap-storage-check` reads what `ap-disk-series` writes) |
| E, reaches people, the PC and the cloud | `ap-login-alarm`, `ap-morning`, `ap-dashboard-feed`, `ap-cloud-cost`, `ap-battery-guard.service`, `ap-observatory-page.service` | their secrets, `host-state/` files and the hand delivery below are in place |
| F, changes main and this host | `ap-merge`, then `ap-deliver` | part 1 is done, and the Lead says so in the store |

A name without an ending is a timer. In no group: `ap-pg.service` is enabled since step 6; `ap-door.service` and `ont-serve.service` stay disabled.

- **After A, the Git hooks.** Without a roster they refuse every commit and push (`roster_unreadable`), and without them nothing guards one: commit and push nothing from this host until they stand. `systemctl start ap-pupil-terms.service` (its exit 1 can mean a source that is not back yet: read `faults`), then check each list (`R=/var/lib/agent-platform/private/pupil-terms; test -s "$R/roster.json" && test -s "$R/roster-lms.json" && test -s "$R/roster-studio.json"` — the hooks take whatever is there, so a missing one is no error and its names pass unseen), then `host/README.md`, "Install and undo", whose copy of the old files finds none here. Before the first commit: `git config --global user.name agents; git config --global user.email agents@agents.invalid` (else the machine's own name goes into public history).
- **After B, the way to Drive.** `systemctl start ont-backup.service ont-backup-academy.service`, then `ap-restore-drill.service` and `ap-restore-drill-academy.service`: each fetches the newest copy and compares it in a scratch database. They refuse a copy older than 26 hours (`remote_backup_old`), so they say nothing before B, and nothing about the stores that are in use.
- **Before E, one delivery by hand.** Run `ONT_ROLE=deliver ap deliver < /etc/agent-platform/deliver.json` and read it to its end (repeating until `"end":"current"` and `"ont_pg_corpus"` is `"installed"` or `"same"`, as in step 14 of `recover-host.md`): `ap-dashboard-feed` and `ap-observatory-page` in group E are installed by a delivery alone.

## 6. Done

Reboot once. Straight after a boot `systemctl --failed` is empty whatever is broken, so start each enabled service once by hand in the order of the table, then read `systemctl --failed` (empty or each line has a reason). Then confirm `systemctl list-unit-files 'ap-*' 'ont-*' --state=enabled` names the units of the table and `ap-pg.service` and no other, `ap status --brief` answers, the next hourly backup is on the remote, and the next merge is delivered by the timer.
