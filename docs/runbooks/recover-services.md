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
  install -d -m 700 "$A"
  printf '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"academy","user":"academy_engine","domains":[{"name":"academy_memory","pg_schema":"academy_memory"}]}\n' > "$A/backend.json"; chmod 600 "$A/backend.json"
  python3 -I -B scripts/ap-pg private-check )
```

`$A/roles.json` is in no repository and no copy: take `deploy/roles.json` and add `attest_verifier` and `academy_runner` to `uid:0` (mode 0644). Then `install -m 644 host/etc/agent-platform/backup-academy.json /etc/agent-platform/`. Read back: `private-check` says `"ok":true`; `bash scripts/restore-drill.sh` with the environment of `deploy/ap-restore-drill-academy.service` compares every row count.

## 3. Work, private rows and host settings

1. Clone the repositories that `checkouts` in `/etc/agent-platform/deliver.json` names, and those of `host/programs.json`. Take `deliver.json` from `host-state/`, not from `deploy/`: the two differ.
2. The live copy: `recover-host.md`, step 14, and its `RESTORE.txt`.
3. The private copies, `vps-private-copy-enc`: for each set the newest `<set>-<stamp>.tar.zst.gpg` (the sets: `copy` in `host/private-copy.json` and each private program of `host/programs.json`). `gpg -d | zstd -d | tar -x -C <empty 0700 directory>`; the paths inside are those below `/`; look, then move. The program `learning` has its only history here.
4. Host settings of `host/deployments/`: slices, cron, update hour, firewall (`nft -c -f` first; `/etc/host-firewall.d/tailnet.nft` from `host-state/`), Git configuration and hooks (`host/README.md`). The SSH files and the login path are the owner's, with a second session open.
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

`ap-door.service` and `ont-serve.service` stay disabled. A name without an ending is a timer.

## 6. Done

Reboot once. Then `systemctl --failed` is empty or each line has a reason, `systemctl list-unit-files 'ap-*' 'ont-*' --state=enabled` equals the table, `ap status --brief` answers, the next hourly backup is on the remote, and the next merge is delivered by the timer.
