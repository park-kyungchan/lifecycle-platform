# Recover the services (step 14 of recover-host.md)

Status: **written on 2027-01-01 from the code and the host's installed files; not yet done by anybody.** Bare machine only, after step 13. Put the time beside each part.

## 1. Before anything is enabled

- The old host is off, and the newest `pg-hot-*` on the remote is the one that step 13 wrote.
- What happened after the dump is missing in the store: compare `git log --merges --since=<stamp of the dump>` of each repository with `ap merge status`. A merge that the store still calls queued but `main` already holds is withdrawn (`ap merge withdraw`) before the train wakes.
- The key was removed in step 10. Fetch it again into a 0700 directory of `/dev/shm` for parts 2 and 3, as steps 4-5 do, and remove it after part 3.

## 2. The Academy store

Fetch, decrypt and verify as in steps 4-5, with `B=gdrive-lifecycle:vps-academy-backup-enc` and `pg-academy-` in place of `pg-hot-`, to `$W/f.tar`. Then:

```bash
( set -euo pipefail; cd /root/workspace/platforms/lifecycle-platform; A=/var/lib/ontology-platform/academy; test ! -e "$A/backend.json"
  python3 -I -B scripts/ap-pg private-create
  python3 -I -B scripts/ap-pg restore --file "$W/f.tar" --database academy --into academy
  python3 -I - "$W/f.tar" <<'PY'
import json, subprocess, sys, tarfile
def ask(sql):
    return subprocess.run(["docker", "exec", "-i", "--user", "postgres", "ap-pg", "psql", "-X", "-At", "-v", "ON_ERROR_STOP=1", "-U", "postgres",
                           "-d", "academy"], input=sql, text=True, capture_output=True, check=True).stdout.splitlines()
want = json.load(tarfile.open(sys.argv[1]).extractfile("academy.counts.json"))["tables"]
names = ask("""SELECT '"' || n.nspname || '"."' || c.relname || '"' FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
  WHERE c.relkind IN ('r', 'p') AND c.relpersistence <> 't' AND n.nspname NOT IN ('pg_catalog', 'information_schema', 'pg_toast')""")
have = {t: int(ask(f"SELECT count(*) FROM {t}")[0]) for t in names}
wrong = sorted(t for t in want.keys() | have.keys() if want.get(t) != have.get(t))
print("equal" if want and not wrong else "DIFFERS", len(want), "tables", wrong)
sys.exit(1 if wrong or not want else 0)
PY
  install -d -m 700 "$A"
  printf '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"academy","user":"academy_engine","domains":[{"name":"academy_memory","pg_schema":"academy_memory"}]}\n' > "$A/backend.json"; chmod 600 "$A/backend.json"
  python3 -I -B scripts/ap-pg private-check )
```

`$A/roles.json` is in no repository and no copy: take `deploy/roles.json` and add `attest_verifier` and `academy_runner` to `uid:0` (mode 0644). Then `install -m 644 host/etc/agent-platform/backup-academy.json /etc/agent-platform/`.

Read back: the block says `equal` and `"ok":true`. It counts the tables of `academy` itself against the dump's own counts, before the marker stands, because a function called through `ont` adds a row to `fn_calls`. At `DIFFERS`, or when the dump holds no `academy.counts.json`, the block stops and writes no marker: take the next older dump. `ap-pg restore` wants an empty database, so the Lead first drops `academy` (part 7, step 5), which then holds this failed copy alone.

## 3. Work, private rows and host settings

1. `host-state/` was unpacked before step 12 (`recover-host.md`, the command under step 14). Put back by `RESTORE.txt` what it lists for `/etc/agent-platform` (`deliver.json` from here, not from `deploy/`: the two differ), `/etc/host-firewall.d`, `held-paths.json` and the drop-ins; not the two `backend.json`, which step 8 and part 2 wrote, and not `/etc/gitconfig` (part 5). Then clone the repositories that `checkouts` in `deliver.json` names, and those of `host/programs.json`.
2. That command unpacks nothing else. The work lies in the same archive, `live-copy.tar.gz` beside `extract/`: unpack it whole into an empty 0700 directory and follow steps 2 to 4 of `RESTORE.txt` (`work/`, `archive/`, `bundles/`, `EQUAL.txt`).
3. The private copies, `vps-private-copy-enc`: for each set the newest `<set>-<stamp>.tar.zst.gpg` (the sets: `copy` in `host/private-copy.json` and each private program of `host/programs.json`). `gpg -d | zstd -d | tar -x -C <empty 0700 directory>`; the paths inside are those below `/`; look, then move. The program `learning` has its only history here.
4. Host settings of `host/deployments/`: slices, cron, update hour, firewall (`nft -c -f` first; it includes `/etc/host-firewall.d/tailnet.nft`). The SSH files and the login path are the owner's, with a second session open.
5. `gcloud`, `tailscale`, `bun`, Node, `nftables`, `bubblewrap`, `adb` and `cryptsetup` are not in step 1.
6. Corpus vectors: in no hot dump. `docs/runbooks/ap-pg.md`, "The first use", builds them from a served release of `lifecycle-corpus`.

## 4. The programs

Each by its own installer, effects off: `scripts/gang-a-install` and `scripts/install-edu-ops.sh` of academy-tools, `deploy/install` of studio, `deploy/install.sh` of learning, `tools/install_host.sh` and `tools/install_agent.sh` of phone-harness-workspace, the observatory release of kcpalantir-dashboard, the LINE gateway from the set `small`. Then `tailscale serve` for each page and the funnel for `/line/webhook` and `/line/media` alone.

## 5. The timers, group by group

The files first, nothing enabled; a unit whose file is there is never enabled by a delivery, so every line below is needed:

```bash
( set -euo pipefail; cd /root/workspace/platforms/lifecycle-platform; install -m 644 deploy/*.service deploy/*.timer /etc/systemd/system/; systemctl daemon-reload )
```

`systemctl enable --now` one group, read its journal, then the next:

| Group | Units | Only when |
| --- | --- | --- |
| A, this host alone | `ap-pg-dump-hot`, `ap-pg-dump`, `ap-load-series`, `ap-storage-check`, `ap-observatory-record`, `ap-measure-sessions`, `ap-wall-count`, `ap-pupil-terms` | part 2 is read back |
| B, writes backups | `ont-backup`, `ont-backup-academy` | the old host is off |
| C, reads outside | `ap-watch`, `ap-watch-settings`, `ap-quota-feed`, `ap-credit-feed`, `ap-bypass-audit`, `ap-pupil-texts`, `ap-record-triage`, `ap-pc-memory`, `ap-restore-drill`, `ap-restore-drill-academy` | step 12 is done |
| D, copies and removes files | `ap-live-copy`, `ap-private-copy`, `ap-shelf`, `ap-disk-series`, `ap-disk-auto-prune`, `ap-place` | part 3 is whole: a copy of a half-empty host would be the newest one |
| E, reaches people, the PC and the cloud | `ap-login-alarm`, `ap-morning`, `ap-dashboard-feed`, `ap-cloud-cost`, `ap-battery-guard.service`, `ap-observatory-page.service` | their secrets and `host-state/` files are in place |
| F, changes main and this host | `ap-merge`, then `ap-deliver` | part 1 is done, and the Lead says so in the store |

A name without an ending is a timer. In no group: `ap-pg.service` is enabled since step 6; `ap-door.service` and `ont-serve.service` stay disabled.

- **After A, the Git hooks.** Without a roster they refuse every commit and push (`roster_unreadable`), and without them nothing guards one: commit and push nothing from this host until they stand. `systemctl start ap-pupil-terms.service` (its exit 1 can mean a source that is not back yet: read `faults`), `test -s /var/lib/agent-platform/private/pupil-terms/roster.json`, then `host/README.md`, "Install and undo", whose copy of the old files finds none here.
- **After B, the way to Drive.** `systemctl start ont-backup.service ont-backup-academy.service`, then `ap-restore-drill.service` and `ap-restore-drill-academy.service`: each fetches the newest copy and compares it in a scratch database. They refuse a copy older than 26 hours (`remote_backup_old`), so they say nothing before B, and nothing about the stores that are in use.

## 6. Done

Reboot once. Then `systemctl --failed` is empty or each line has a reason, `systemctl list-unit-files 'ap-*' 'ont-*' --state=enabled` names the units of the table and `ap-pg.service` and no other, `ap status --brief` answers, the next hourly backup is on the remote, and the next merge is delivered by the timer.

## 7. Instead of a bare machine: an image of the old host

Not done by anybody, and whether the provider has an image and a rescue system was not read. An image brings the sign-ins back, and with them everything that acts. Started as it is, `ont-backup.timer` (`Persistent=true`) uploads the old store under the present time, so the newest name on the remote is the oldest data, and `ap-merge.timer` runs after a minute.

1. Before the image is restored, on another machine with steps 1-2 of `recover-host.md`: write down the newest `pg-hot-*` and `pg-academy-*`. From here on those two names are fetched, never "the newest".
2. In the provider's rescue system, the disk mounted at `$R`: `systemctl --root="$R" get-default` (write it down), then `systemctl --root="$R" set-default rescue.target`. Where that cannot be done before the first start, do not use the image.
3. Start it. Only the rescue shell on the console comes up, without network. Disable every unit of the table in part 5 and every unit of the programs (part 4): `cd /etc/systemd/system && systemctl disable $(ls ap-*.timer ont-*.timer) ap-battery-guard.service ap-observatory-page.service`, and the same for what `ls multi-user.target.wants timers.target.wants sockets.target.wants` still shows of them. `ap-pg.service` stays. Set the old default target again and reboot.
4. The work store: the named `pg-hot-*` by `docs/runbooks/ap-pg.md`, "Hot restore procedure", step 2, schema by schema. Not by "Restore a dump": that one is for a full dump only.
5. The Academy store: `scripts/ap-pg dump-private` keeps what the image held; then `docker exec --user postgres ap-pg psql -U postgres -c 'DROP DATABASE academy WITH (FORCE)'`, since `ap-pg restore` takes only an empty database, and part 2 with the named file, without its first `test`: the marker stands already and is written again the same.
6. Then parts 1, 5 and 6 as on a bare machine.
