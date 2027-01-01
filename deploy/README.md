# deploy: the timer of `ap deliver`

The files of this directory make `ap deliver` run with no session in the path. The contract of the command, its request, its ends and its records: `crates/ap/README.md`, section "Delivery".

| File | What it is | Where it lies on the host |
| --- | --- | --- |
| `ap-deliver.service` | Two runs of `/usr/local/bin/ap deliver`, one after the other, each with the host's request on stdin: the second installs what landed during the first (`specs/ap/deliver.md` R84) (`Type=oneshot`, in `agents.slice`, which holds the host's CPU and memory limits; `Nice=10`; at most an hour for each run). `SuccessExitStatus=2`: a refusal (exit 2, nothing installed — except `pg_ddl_failed` and `pg_pack_version_downgrade` with `outcome: installed`, where the pair is at T and the next run retries the store step) is no failure of the unit and the second run follows it; the exits 3, 4 and 5 fail it and end it | `/etc/systemd/system/ap-deliver.service` |
| `ap-deliver.timer` | Starts the service ten minutes after boot and ten minutes after each run ended | `/etc/systemd/system/ap-deliver.timer` |
| `deliver.json` | The timer's request of this host: `repository`, `url`, `state` (`/var/lib/agent-platform/deliver`), `build_lock` (the build lock `scripts/install-ap.sh` names), `build_wait_seconds: 480` (wait up to eight minutes for that lock), `etc` (this repository itself, `park-kyungchan/lifecycle-platform`: delivery also runs `host/scripts/install-etc.sh` of the tip it delivered, which installs the host's configuration files from `host/etc/`, section "The configuration files"), and `pc` (the PC checks account `apcheck@ap-checks`, host `pc`, and target `/home/apcheck/.cargo/bin/ont`: delivery pushes the host's `ont` binary to the checks account when the PC is reachable, section "The PC checks engine"). It has no `by` and no `reason`: that is the timer's form. It has no member `engine`: every call installs the engine of `engine/` of the tip and a higher version of `ontology/work.schema.json` (section "The engine and the schema"); a request that still carries `engine` is accepted and the member ignored (`specs/ap/deliver.md` R14) | `/etc/agent-platform/deliver.json` |
| `sysusers.d/agent-platform.conf` | System accounts for agent-platform services (`ap-rule` `970:970`, `ap-stage` `971:971`, `/nonexistent`, `/usr/sbin/nologin`, locked password): applied idempotently by `scripts/install-ap.sh` via `systemd-sysusers` during `ap deliver` (before `mv` of the new `ap` binary, without adding a `deploy/*.service` file that would conflict with `specs/ap/deliver.md` R52) and read back against `passwd` and `group` | Host `/etc/passwd`, `/etc/group`, `/etc/shadow`, `/etc/gshadow` (via `systemd-sysusers`) |
| `tmpfiles.d/agent-platform-runs.conf` | The directory of the run sidecars, and one age line for each directory this repository makes under `/tmp` (`specs/ap/hygiene.md` R1): installed by `scripts/install-ap.sh`; the clean is the host's own daily `systemd-tmpfiles-clean.timer` | `/etc/tmpfiles.d/agent-platform-runs.conf` |
| `ap-storage-check.service` | Daily read-only run of `scripts/ap-storage-check --record /var/lib/agent-platform/storage-check.jsonl --latency-from-pg work --fail-on-measurement-failure` (`Type=oneshot`, `Slice=night.slice`, `Nice=10`, `Environment=ONT_ROLE=verifier`, R52 confinement lines; exits 1 only when `measurement_failed` is non-empty so `ap watch`'s `services` detector reports `failed ap-storage-check.service`, while Stage 3 triggers keep `status: "warn"` in the record and exit 0, and `ap watch`'s `storage` detector opens a finding per met trigger) | `/etc/systemd/system/ap-storage-check.service` |
| `ap-storage-check.timer` | Starts `ap-storage-check.service` daily at 17:40:10 UTC (`OnCalendar=*-*-* 17:40:10 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-storage-check.timer` |
| `ap-pg.service` | PostgreSQL 17 with pgvector: `docker run --rm` of the container `ap-pg` from `pgvector/pgvector` pinned by digest, data in `/var/lib/agent-platform/pg/data`, `--publish 127.0.0.1:5432:5432` only, `--memory 1536m --memory-swap 1536m`, `--oom-score-adj -500`, `--cpus 1`, `shared_buffers=384MB`, `maintenance_work_mem=256MB`, `POSTGRES_PASSWORD_FILE` of a throwaway bootstrap in `RuntimeDirectory=ap-pg`, `--volume /run/ap-pg/socket:/var/run/postgresql` (the server's Unix socket `/run/ap-pg/socket/.s.PGSQL.5432`); `ExecStartPre` `scripts/ap-pg prepare`, `ExecStartPost` `scripts/ap-pg roles`, `Restart=on-failure`, no `ONT_ROLE`, R52 confinement lines, `WantedBy=multi-user.target` (section "PostgreSQL (ap-pg)") | `/etc/systemd/system/ap-pg.service` |
| `ap-pg-dump.service` | Daily `scripts/ap-pg dump`: `pg_dump -Fc` of every database into `/var/lib/agent-platform/pg/dumps/ap-pg-<UTC stamp>.dump`, the newest 3 kept and older ones deleted only when proved on Drive in `pg-dumps-old` (`restorable`, `pruned` or `closed` with matching manifest; fails `dumps_not_on_drive` if more than 6 remain) (`Type=oneshot`, `Slice=night.slice`, `Nice=10`, `IOSchedulingClass=idle`, `TimeoutStartSec=3600`, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-pg-dump.service` |
| `ap-pg-dump.timer` | Starts `ap-pg-dump.service` daily at 17:10:15 UTC (`OnCalendar=*-*-* 17:10:15 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-pg-dump.timer` |
| `ap-pg-dump-hot.service` | Every-15-minute `scripts/ap-pg dump-hot`: `pg_dump -Fc -N public -Z zstd:9` of every non-scratch database into `/var/lib/agent-platform/pg/dumps/ap-pg-hot-<UTC stamp>.dump`, tiered retention (`8` recent, `24` hourly, `3` daily) with 10 GiB free-space floor (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `TimeoutStartSec=900`, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-pg-dump-hot.service` |
| `ap-pg-dump-hot.timer` | Starts `ap-pg-dump-hot.service` every 15 minutes (`OnCalendar=*-*-* *:03,18,33,48:15 UTC`, `Persistent=true`; `ont-backup` adds one hot dump at `:00`) | `/etc/systemd/system/ap-pg-dump-hot.timer` |
| `ap-disk-series.service` | Daily run of `scripts/ap-disk-series --output /var/lib/agent-platform/measure/disk.jsonl` (`Type=oneshot`, `Slice=night.slice`, `Nice=19`, `IOSchedulingClass=idle`, `TimeoutStartSec=3600`, R52 confinement lines; appends `/` size/used/free bytes plus overall and per-root top five subdirectories under the twelve default roots via bounded `du -x`; exits 1 on measurement failure so `ap watch` opens `failed ap-disk-series.service`; non-destructive `ExecStartPost=-` runs `scripts/ap-disk-archive-hook` (`upload --verify`, `plan`, and ciphertext `upload` to `gdrive-lifecycle:` only when `/` free `<30 GiB` or reclaimable `>=1 GiB`, skipping classes with an `uploaded`, `verified` or `restorable` record, never `prune`)) | `/etc/systemd/system/ap-disk-series.service` |
| `ap-disk-series.timer` | Starts `ap-disk-series.service` daily at 15:05:10 UTC (`OnCalendar=*-*-* 15:05:10 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-disk-series.timer` |
| `ap-disk-auto-prune.service` | Two-hourly run of `scripts/ap-auto-prune` (`specs/ap/archive.md` R65; `Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `MemoryHigh=1200M`, `MemoryMax=1800M`, `TimeoutStartSec=5400`, `Environment=ONT_ROLE=prune_runner`, R52 confinement lines): uploads, verifies, proves, and under an active `v3_host_restore` policy prunes `agy-sessions` (age 1 day), and verifies/proves `pg-dumps-old`; stop by creating `/var/lib/agent-platform/archive/STOP` | `/etc/systemd/system/ap-disk-auto-prune.service` |
| `ap-disk-auto-prune.timer` | Starts `ap-disk-auto-prune.service` every two hours at :20 UTC (`OnCalendar=*-*-* 00/2:20:00 UTC`, `RandomizedDelaySec=5m`, `Persistent=true`) | `/etc/systemd/system/ap-disk-auto-prune.timer` |
| `ap-live-copy.service` | Nightly `scripts/ap-live-copy`: encrypted gzip-6 copy (identical content stored once, later copies as `tarfile.LNKTYPE` hard links; files up to 4 MiB equal to a blob on `refs/remotes/origin/main` listed in `EQUAL.txt`) of the homes of open programs (`host/programs.json`), the older task directories and the finished works in `/root/workspace/archive` (`specs/ap/archive.md` R67) and bundles of unpushed commits (branches and detached HEADs, excluding only remote main) for allowlisted engineering repositories (`lifecycle-platform`, `kcpalantir-dashboard`, plus `lifecycle-corpus` at `/root/workspace/external/reference-docs`), and `archive-state/` (`log.jsonl` cut after the last newline at its opening size, and `<name>.manifest.gz` directly in `--archive-state`, default `/var/lib/agent-platform/archive`, regular files only, no symlinks, unfiltered because each manifest already lies in its own encrypted archive on the same Drive; missing or unreadable counts as `unread` and exits 4), and `host-state/` (non-secret host settings under `--host-root`, default `/`: the fixed list in `/etc/agent-platform` (`backup.json`, `backup-academy.json`, `backup-recipient.asc`, `deliver.json`, `cloud-cost.json`, `credit-feed.json`, `observatory-allow.json`, `protected-worktrees.json`), regular files in `/etc/host-firewall.d/`, `backend.json` of both stores, `/var/lib/agent-platform/archive/held-paths.json`, `/etc/systemd/system/{ap,ont}-*.service.d/*.conf`, `/etc/gitconfig`, and `host-state/rclone.txt` holding only each remote's name, `type`, and `root_folder_id` via `configparser` without interpolation and short value patterns; no symlinks followed, 64 KiB cap, short secret-prefix check refusing `holds_a_credential` without content, pupil-term filter refusing `student_term` and masking matching names as `(name-left-out)`, omitted paths listed in `host-state/ABSENT.txt` without stopping the copy or counting as `unread`), excluding `real`, `wt`, `target`, `node_modules`, `.git`, store/evidence/batch/proof/checkpoint dumps, nested archives/databases, academy/edu/student/lesson/phone/private paths, symlinks, credential and env files, and any file matching student names or keys held on the host (read from the live academy store—SQLite or PostgreSQL as named by `backend.json`—via `scripts/ap_pupil_store.py`, refusing exit 3 with `student_terms_failed` and the reader code when missing, empty, unreadable or moved; `--check-store` checks it with no config, lock or copy) (does not hold uncommitted changes, stashes or ignored files of worktrees: save work in progress as a commit on its branch), reporting counts (`files`, `links`, `equal`, `changed`, `skipped`, `named`, `unread`, `cpu`) and names (left out when matching student terms) and seconds of up to ten task directories (exit 0 ok/busy, 2 config, 3 copy error, 4 partial with unreadable file/dir/repo still uploaded so `ap watch` alerts), to `vps-live-copy-enc`, keeping seven, then `ExecStartPost=` runs `scripts/restore-drill.sh` with `AP_DRILL_ONLY=live-copy` in a private `TemporaryFileSystem=/dev/shm:size=4G,mode=0700` (with `ExecStopPost` cleanup; no `eval_run`, no plaintext on disk, fails `live_copy_old` when >26h old or `live_copy_unreadable`, skipped if the upload fails; `Type=oneshot`, `Slice=night.slice`, `Nice=19`, `IOSchedulingClass=idle`, `TimeoutStartSec=10800` covering both lines together, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-live-copy.service` |
| `ap-live-copy.timer` | Starts `ap-live-copy.service` nightly at 18:00 UTC (`OnCalendar=*-*-* 18:00:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-live-copy.timer` |
| `ap-private-copy.service` | Nightly `scripts/ap-private-copy`: encrypted `zstd -6` + `gpg` copy (recipient read from `AP_BACKUP_CONFIG`, default `/etc/agent-platform/backup.json`) of the sets in `host/private-copy.json` (`copy`: `edu-lessons`, `small`, `bundles-open`, `bundles-asks`, `studio-data`, `studio-commits`, `academy-tasks`, `academy-papers`, `academy-records`, `academy-real`, three `lesson-marble` and five `lesson-real` sets; `left_out`: paths with reason starting with `made again by `, `not copied: ` or `waits for `) and one set for each private program of `host/programs.json` (no directory named `real` but those that the table `real` names by the owner's word; leaves out the `wt/` directly in a program's home and names it; passes over and names a missing home while another home of that program is there, refuses other missing sources by set name, sets over `500 MiB` with `set_too_large`, and forbidden paths `/etc/line-gateway/env`, `/var/lib/phoneagent`; skips credential-like names including inside `/.git/`, `.ssh`/`.gnupg`, symlinks by name, and `.git/config` files holding credentials; SQLite online backup with `integrity_check`, refusing empty sets and zero-byte databases; exclusive lock `/run/lock/ap-private-copy.lock`, exit 4 when busy; plain data only in a mode-`0700` `/dev/shm/pcopy.*` directory with `TemporaryFileSystem=/dev/shm:size=1500M,mode=0700`, `MemoryMax=2G`, `After=ap-live-copy.service`, and `ExecStopPost` cleanup), plus `open-refused` (on a full run without `--set`, non-credential regular files refused by name inside homes of `copy: open` programs, with no age cutoff, when any exist; runs before sets holding `real`) to `gdrive-lifecycle:vps-private-copy-enc`. Fetches, decrypts and compares every file hash; deletes nothing on the remote, where every archive of every set stays. Prints counts and hashes only for copied data. After copying, lists what lies directly below `/root/workspace/work`, `/root/workspace/archive` and `/root/workspace/tools` and is in no copy and not named as left out, or still waits for a word while it is worked on (`specs/ap/archive.md` R66), masking names matching `DOMAIN_RE` as `<academy directory>` and exiting 1 if any remain (`Type=oneshot`, `Slice=night.slice`, `Nice=19`, `IOSchedulingClass=idle`, `TimeoutStartSec=3600`, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-private-copy.service` |
| `ap-private-copy.timer` | Starts `ap-private-copy.service` nightly at 18:40 UTC (`OnCalendar=*-*-* 18:40:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-private-copy.timer` |
| `ap-load-series.service` | One run a minute of `scripts/ap-load-series --output /var/lib/agent-platform/measure/load.jsonl` (`Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `TimeoutStartSec=50`, no `ONT_ROLE`, R52 confinement lines; appends `{at, load1, cpus, agents_slice}` and keeps 30 days, section "Minute load series") | `/etc/systemd/system/ap-load-series.service` |
| `ap-load-series.timer` | Starts `ap-load-series.service` at second 0 of every minute (`OnCalendar=*-*-* *:*:00 UTC`, `AccuracySec=1s`, `Persistent=false`) | `/etc/systemd/system/ap-load-series.timer` |
| `ap-pc-memory.service` | Runs `scripts/ap-pc-memory` every two minutes (`Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `TimeoutStartSec=50`, `StateDirectory=agent-platform/pc-memory`, `ProtectSystem=strict`, `ProtectHome=read-only`, `ReadWritePaths=/var/lib/agent-platform/pc-memory`, no `ONT_ROLE`, R52 confinement lines; reads `ssh` and `identity` from `hosts.pc.windows.target` without following a link at the last component of the path (the directory is root's) and writes `/var/lib/agent-platform/pc-memory/windows.json` mode `0644`) | `/etc/systemd/system/ap-pc-memory.service` |
| `ap-pc-memory.timer` | Starts `ap-pc-memory.service` every two minutes (`OnCalendar=*-*-* *:00/2:00 UTC`, `AccuracySec=1s`, `Persistent=false`) | `/etc/systemd/system/ap-pc-memory.timer` |
| `ap-observatory-record.service` | Every-five-minute read-only run of `scripts/ap-observatory-record run --state /var/lib/agent-platform/observatory --out /var/lib/agent-platform/observatory/record.json --timer-rest 3300 --explanations /opt/observatory/current/sources.json` (about one record in an hour on the timer unless a screen asks; `road.check_s` is `null` since `ci-levels.json` is no longer written; `Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=30%`, `MemoryMax=256M`, `TimeoutStartSec=240`, `Environment=HOME=/root`, `PATH` with `/root/.local/bin`, `Environment=ONT_ROLE=verifier`, `StateDirectory=agent-platform/observatory`, `StateDirectoryMode=0700`, `ProtectSystem=strict`, `ProtectHome=read-only`, `ReadWritePaths=/var/lib/agent-platform/observatory`, R52 confinement lines; `specs/ap/observatory.md` R22, R29) | `/etc/systemd/system/ap-observatory-record.service` |
| `ap-observatory-record.timer` | Starts `ap-observatory-record.service` every five minutes at minute 4 (`OnCalendar=*-*-* *:04/5:00 UTC`, `AccuracySec=1s`, `Persistent=false`) | `/etc/systemd/system/ap-observatory-record.timer` |
| `ap-observatory-page.service` | Always-on Unix-socket server running `/usr/local/bin/ap-observatory-page serve` behind `tailscale serve` (`Type=simple`, `Restart=on-failure`, `RestartSec=5`, `CPUQuota=20%`, `MemoryMax=96M`, `Environment=ONT_ROLE=none`, `RuntimeDirectory=observatory-page` mode `0700`, `StateDirectory=agent-platform/observatory-page` mode `0700`, `ProtectSystem=strict`, `ProtectHome=yes`, `RestrictAddressFamilies=AF_UNIX`, `TemporaryFileSystem=/run:ro`, `BindPaths=/run/observatory-page`, `BindReadOnlyPaths=/run/systemd`, `ConditionPathExists=` for `/usr/local/bin/ap-observatory-page`, `/opt/observatory/current/release.json` and `/etc/agent-platform/observatory-allow.json`, R52 confinement lines, `WantedBy=multi-user.target`; `specs/ap/observatory-page.md` R14). `ap deliver` installs both the unit file and `/usr/local/bin/ap-observatory-page` (mode `0755`, preserving `ProtectHome=yes`), restarting an already-running unit via `try-restart` guarded by `<state>/observatory-page.restart-pending` (`specs/ap/deliver.md` R92); on a brand-new host, run `systemctl start ap-observatory-page.service` by hand once the program, release and allow file exist (`try-restart` does not start an inactive unit) | `/etc/systemd/system/ap-observatory-page.service` |
| `ap-bypass-audit.service` | Hourly run of `scripts/ap-bypass-audit` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `CPUQuota=15%`, `TimeoutStartSec=600`, `Environment=ONT_ROLE=watch`, `Environment=HOME=/root`, R52 confinement lines; `specs/ap/watch.md` R55): reads with the host's `gh` login, read-only, the rule suites of `main` of the last day of `park-kyungchan/lifecycle-platform`, `park-kyungchan/academy-tools` and `park-kyungchan/lifecycle-corpus`, keeps those whose result is `bypass`, and for each one the store does not hold yet opens the finding `bypass-<repo name>-<rule suite id>` (kind `security`, severity `act`, detector `watch:bypass-audit`, evidence the rule suite's URL) with `open_finding`, claiming `watch` in the request; a Lead closes it with the owner's word. It never edits a ruleset; exits 1 when a repository could not be read or an apply failed, so `ap watch` opens `failed ap-bypass-audit.service`. Read a run with `journalctl -u ap-bypass-audit.service -n 3 -o cat` (one JSON line of counts) | `/etc/systemd/system/ap-bypass-audit.service` |
| `ap-bypass-audit.timer` | Starts `ap-bypass-audit.service` every hour at :15 (`OnCalendar=*:15:00`, `Persistent=false`; the window of one day is read again each hour) | `/etc/systemd/system/ap-bypass-audit.timer` |
| `ap-credit-feed.service` | Hourly run of `scripts/ap-credit-feed` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `CPUQuota=15%`, `Environment=ONT_ROLE=watch`, R52 confinement lines): reads the Cloud Billing standard usage cost export (dataset `billing_export` of the host's gcloud project, all projects of the billing account) with root's Google ADC, each query a job whose result goes to the table `credit_feed_result` of that dataset (a query without a destination makes a hidden result dataset whose grant the organization's domain-restricted sharing refuses) and writes each GCP credit pool of the host file `/etc/agent-platform/credit-feed.json` (`{"pools":{"<pool>":{"credit_id","start","anchor"?:{"remaining","at"}}}}`, by hand, never in this repository; an anchor is a remainder read in the Console, used when the export begins after the credit's start) its remainder (original of its `remaining_units` minus the export's credits of exactly that credit id) by `upsert_credit_pool`, claiming `watch` in the request; a pool the export does not cover from its start is left unchanged and the run exits 1, so `ap watch` opens `failed ap-credit-feed.service` | `/etc/systemd/system/ap-credit-feed.service` |
| `ap-credit-feed.timer` | Starts `ap-credit-feed.service` every hour at :45 (`OnCalendar=*:45:00`, `Persistent=false`) | `/etc/systemd/system/ap-credit-feed.timer` |
| `ap-cloud-cost.service` | Hourly run of `/usr/bin/python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/cloud-cost/watch.py` (`timeout -k 10 900`, so an overrun ends with 124, or 137 after SIGKILL) then `caps.py` with `StateDirectory=agent-platform/cloud-cost` (`StateDirectoryMode=0700`), `WorkingDirectory=/var/lib/agent-platform/cloud-cost` and `ReadWritePaths=/var/lib/agent-platform/cloud-cost` (`Type=oneshot`, `After=network-online.target`, `Wants=network-online.target`, `Nice=10`, no `Slice=agents.slice`, `TimeoutStartSec=1200`, `Environment=ONT_ROLE=watch`, R52 confinement lines; `StandardOutput=journal` and `StandardError=journal`). Host config lives in `/etc/agent-platform/cloud-cost.json` (by hand, never in this repository: `krw_per_usd`, `vm` including optional `nat_krw_per_day`, `credits`, `reserve_krw`, `vertex_ledger`, `main_project`, `vertex_service_id`, `caps`). `watch.py` reads credit size and expiry from that config (no store dependency for computing spend), computes ongoing post-stop fixed daily cost (disks + Cloud NAT) from the bill floored by config, stops the VM first at 98% or new card charges before running `gate.py close` with a 240 s bound, projects worst-case VM, disk and NAT spend from `last_good` on billing errors (closing only if projected use reaches the limit, while still exiting 1), and opens an urgent `open_finding` naming disks, Cloud NAT, the daily KRW rate and the UTC date from 98% or within 14 days of expiry. `caps.py` runs whatever `watch.py` ended with, and the unit exits with both codes OR'd so either failure fails it and `ap watch` opens `failed ap-cloud-cost.service`. In the last 3 hours of the last day in Los Angeles (`hour >= 21`), `caps.py` sets the dynamic Vertex cap to `left - reserve` so the new month does not inherit the prior month's gross cap (Vertex may pause during those 3 hours and Google lifts it at the month change; a dynamic cap `ENFORCED` outside that window while `left > reserve` prints `WRONG` and fails the unit). Way back: run `systemctl disable --now ap-cloud-cost.timer` and leave the unit files in place; to remove it for good, revert the change | `/etc/systemd/system/ap-cloud-cost.service` |
| `ap-cloud-cost.timer` | Starts `ap-cloud-cost.service` every hour at :44:00 UTC (`OnCalendar=*-*-* *:44:00 UTC`, `RandomizedDelaySec=0s`, `AccuracySec=1s`, `Persistent=true` so a missed run is made up at once) | `/etc/systemd/system/ap-cloud-cost.timer` |
| `ap-dashboard-feed.service` | Fail-closed push publisher installed outside `/root` at `/usr/local/bin/ap-dashboard-feed` with `--schema /usr/local/share/agent-platform/lifecycle-arch-snapshot-v1.schema.json` (`Type=oneshot`, `MemoryMax=128M`, `CPUQuota=15%`, no `ONT_ROLE`, R52 confinement lines + `ProtectSystem=full` + `ProtectHome=yes`, `ConditionPathExists=` guards on Phase 1b secrets): calls `kcpalantir_feed.read_snapshot()` (`SECURITY DEFINER`, zero `SELECT` on `work.*`), adds the open alerts of `ap watch` (`alerts.json`, `specs/ap/watch.md` R57), validates JSON Schema + PII/secret/KRW/domain tripwire, and posts via Cloudflare Access Service Auth + HMAC-SHA256. Every run posts, because the snapshot's time is the host's heartbeat: the Worker of `kcpalantir-dashboard` sends the owner's LINE message when it stops or when an alert opens or closes. A value the feed does not measure is null. A failed run is tried again at most twice (`Restart=on-failure`). `ap deliver` installs the unit files and symmetrically syncs `scripts/ap-dashboard-feed` (mode `0755` under `AP_INSTALL_DIR`) and `schemas/lifecycle-arch-snapshot-v1.schema.json` (mode `0644` under `AP_SHARE_DIR`, mode `0755` directory) together (`specs/ap/deliver.md` R92) | `/etc/systemd/system/ap-dashboard-feed.service` |
| `ap-dashboard-feed.timer` | Starts `ap-dashboard-feed.service` every five minutes, two minutes after each `ap watch` pass (`OnCalendar=*-*-* *:03/5:30 UTC`, `Persistent=false`; 288 pushes a day, at most 864 with every retry, under the 1,000 KV writes/day free-tier cap; skipped cleanly by `ConditionPathExists=` until Phase 1b secrets exist) | `/etc/systemd/system/ap-dashboard-feed.timer` |
| `ap-restore-drill.service` | Monthly run of `scripts/restore-drill.sh` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `UMask=0077`, `Environment=ONT_ROLE=measure`, R52 confinement lines; sweeps stale `/dev/shm/ap-restore-drill.*` dirs, fails `remote_backup_old` when the newest remote copy is older than 26 hours, `remote_backup_future` when its stamp lies more than 1 hour in the future, or `remote_stamp_invalid` when its stamp cannot be parsed, decrypts the newest remote backup of the work's store in an ephemeral `0700` `/dev/shm` directory using the Secret Manager key, checks SHA-256 prefix, restores via `ap-pg restore` and compares table counts on PostgreSQL or checks `PRAGMA integrity_check` and row counts on SQLite, cleans up via `trap` and `ExecStopPost`, and records one `eval_run`; exits non-zero on failure so `ap watch` opens `failed ap-restore-drill.service`) | `/etc/systemd/system/ap-restore-drill.service` |
| `ap-restore-drill.timer` | Starts `ap-restore-drill.service` monthly on day 1 at 20:00 UTC (`OnCalendar=*-*-01 20:00:00 UTC`, `RandomizedDelaySec=10m`, `Persistent=true`) | `/etc/systemd/system/ap-restore-drill.timer` |
| `ap-restore-drill-academy.service` | The same drill for the Academy's store, a unit of its own so that neither drill hides the other: `AP_BACKUP_CONFIG=/etc/agent-platform/backup-academy.json`, `AP_DRILL_DOMAIN=academy_memory`, the record in the store of the work (`AP_DRILL_RECORD_STORE`), skipped without its settings (`ConditionPathExists=/etc/agent-platform/backup-academy.json`), a `/dev/shm` of its own (`TemporaryFileSystem=`) that the sweep of the other drill does not reach; `Environment=ONT_ROLE=measure`, limits and R52 confinement lines as `ap-restore-drill.service`; `ap watch` opens `failed ap-restore-drill-academy.service` | `/etc/systemd/system/ap-restore-drill-academy.service` |
| `ap-restore-drill-academy.timer` | Starts `ap-restore-drill-academy.service` monthly on day 1 at 21:00 UTC (`OnCalendar=*-*-01 21:00:00 UTC`, `RandomizedDelaySec=10m`, `Persistent=true`) | `/etc/systemd/system/ap-restore-drill-academy.timer` |
| `ap-merge.service` | One run of the dispatcher `/usr/local/bin/ap merge run` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `Environment=ONT_ROLE=train`, `Environment=HOME=/root`, `PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin`, R52 confinement lines, no `TimeoutStartSec`; exits 0 or 12) | `/etc/systemd/system/ap-merge.service` |
| `ap-merge@.service` | Template unit running one merge on one trunk (`/usr/local/bin/ap merge run --trunk %i`, `Type=exec`, `SuccessExitStatus=11 13`, `RestartForceExitStatus=13`, `RestartSec=1`, `StartLimitIntervalSec=0` in `[Unit]`, no `[Install]`, no `TimeoutStartSec`, same `Slice`, `Nice`, `Environment` and R52 confinement lines as `ap-merge.service`; exit 11 is a close without landing, read from `ap merge status` or `ap status --wait --pr`, so only exit 12 fails the unit) | `/etc/systemd/system/ap-merge@.service` |
| `deploy/hooks/` | Hook entries for Antigravity (`agy.json`) and Claude Code (`claude.json`), merged at each target's hook key by `scripts/install-content.sh` (section "The CLI hooks") | `/root/.gemini/config/hooks.json`, `/root/.agy-accounts/<account>/.gemini/config/hooks.json`, `/root/.claude/settings.json` (and every Claude Code account's `settings.json`) |
| `ap-merge.timer` | Fallback sweep starting `ap-merge.service` (the dispatcher) one minute after boot and one minute after each run ended | `/etc/systemd/system/ap-merge.timer` |
| `ap-record-triage.timer` | Starts `ap-record-triage.service` (`ap watch --triage-records`, `specs/ap/watch.md` R54) two minutes after it is enabled (`OnActiveSec=2min`, so that `ap deliver`'s `enable --now` of this new timer runs the triage once after its delivery) and one hour after each run began (`OnUnitActiveSec=1h`); read the run with `journalctl -u ap-record-triage.service -n 3 -o cat` (one JSON line of counts) | `/etc/systemd/system/ap-record-triage.timer` |
| `ap-pupil-terms.service` | Daily `scripts/ap-pupil-terms`: rebuilds `/var/lib/agent-platform/private/pupil-terms/roster.json` (0600, parent dirs 0700) from `history` and `heads` of the live academy store (SQLite or PostgreSQL as named by `backend.json`, read via `scripts/ap_pupil_store.py`; refusing `store_moved` if `backend.json` is invalid, unreadable, a link, non-regular, another backend, or changes during the run, `store_unreadable` if the named store cannot be read or lacks the domain, and `store_empty` if empty; `--check-store` checks it without writing, locking or scanning) and legacy capture rosters when present, refusing to drop any existing term; also writes `roster-studio.json` beside it from `--second-names` (default `/var/lib/studio/export/names.json`, a regular non-symlink JSON list of strings up to 1 MiB, terms may leave, refusing `second_names_unreadable` on error and `second_names_absent` when absent while `roster-studio.json` exists, keeping any existing file); and counts tracked file contents (text and binary, not file names) holding a term on `origin/main` (no network) across `/root/workspace/platforms/*` and `/root/workspace/external/reference-docs` (second-list terms count only when not preceded by a Hangul syllable) (`Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `UMask=0077`, no `ONT_ROLE`, R52 confinement lines, `ReadWritePaths=-/var/lib/agent-platform/private`; section "Pupil-terms roster") | `/etc/systemd/system/ap-pupil-terms.service` |
| `ap-pupil-terms.timer` | Starts `ap-pupil-terms.service` two minutes after it is enabled (`OnActiveSec=2min`) and daily at 05:10 UTC (`OnCalendar=*-*-* 05:10:00 UTC`, `RandomizedDelaySec=5m`, `Persistent=true`) | `/etc/systemd/system/ap-pupil-terms.timer` |
| `ap-pupil-texts.service` | Hourly `scripts/ap-pupil-texts`: reads every issue, PR, issue comment, and PR review comment of every public repository in `github/repositories.json` via `gh api --paginate --slurp` against `roster.json` and every other `roster*.json` beside it (their terms count only when not preceded by a Hangul syllable), and against the forms of keys, Korean mobile and resident numbers that the Git hooks refuse (`host/README.md`, "The form rule"; such a hit names its `form`). Keeps no state; a failed repository is named with its error while the rest are still read, and any hit or error exits 1 with one JSON line naming repository, kind and number or URL (never a term or title); clean runs print counts only. Not read: bodies of reviews, commit comments, releases, labels, and texts of archived repositories. (`Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `TimeoutStartSec=900`, `UMask=0077`, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-pupil-texts.service` |
| `ap-pupil-texts.timer` | Starts `ap-pupil-texts.service` every hour at :23:10 UTC (`OnCalendar=*-*-* *:23:10 UTC`, `RandomizedDelaySec=10s`, `FixedRandomDelay=yes`, `Persistent=false`) | `/etc/systemd/system/ap-pupil-texts.timer` |
| `ap-login-alarm.service` | Every-five-minute run of `scripts/ap-login-alarm`: reads `journalctl` (`sshd`, `sshd-session`, `login`), SHA-256 of auth files (HMAC-SHA256 with `<state-dir>/shadow.key` for `/etc/shadow`), `tailscale status --json` (ignoring `tag:ingress`) and `tailscale lock status --json`, and sends at most one Korean mail via Hostinger Mail MCP (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `CPUQuota=15%`, `TimeoutStartSec=120`, `UMask=0077`, no `ONT_ROLE`, `StateDirectory=agent-platform/login-alarm`, `StateDirectoryMode=0700`, `ProtectSystem=strict`, `ProtectHome=read-only`, `ReadWritePaths=/var/lib/agent-platform/login-alarm`, R52 confinement lines; `specs/ap/login-alarm.md`) | `/etc/systemd/system/ap-login-alarm.service` |
| `ap-login-alarm.timer` | Starts `ap-login-alarm.service` every five minutes at minute 1 (`OnCalendar=*-*-* *:01/5:00 UTC`, `AccuracySec=1s`, `Persistent=true`) | `/etc/systemd/system/ap-login-alarm.timer` |
| `ap-morning.service` | Daily `scripts/ap-morning --send` (`Type=oneshot`, `Slice=agents.slice`, `Nice=5`, `CPUQuota=50%`, `MemoryMax=256M`, `TimeoutStartSec=360`, `UMask=0077`, `Environment=TZ=UTC`, `Environment=HOME=/root`, `PATH` with `/root/.local/bin`, `Environment=ONT_ROLE=verifier`, `StateDirectory=agent-platform/morning`, `StateDirectoryMode=0700`, `ProtectSystem=strict`, `ProtectHome=read-only`, `ReadWritePaths=/var/lib/agent-platform/morning`, `Restart=on-failure`, `RestartSec=120`, `RestartPreventExitStatus=2 3`, `StartLimitIntervalSec=2400`, `StartLimitBurst=4`, `After=` and `Wants=network-online.target`, R52 confinement lines; `specs/ap/morning.md`) | `/etc/systemd/system/ap-morning.service` |
| `ap-morning.timer` | Starts `ap-morning.service` daily at 22:00:00 UTC (07:00 in Korea) (`OnCalendar=*-*-* 22:00:00 UTC`, `AccuracySec=1s`, `Persistent=true`, no `RandomizedDelaySec`) | `/etc/systemd/system/ap-morning.timer` |
| `ap-place.service` | Daily `scripts/ap-place pass --from <day>` (`specs/ap/place.md`): writes `/var/lib/agent-platform/place/list.json` (what is half done, foreign or without a copy) and from that day on removes worktrees whose work has landed; before it `scripts/ap-census pass` (`specs/ap/census.md`, read only) writes `census.json` beside it: what nobody owns and what only grows; `Environment=ONT_ROLE=verifier`, `ProtectSystem=strict`, no `PrivateTmp` (it must see the worktrees in `/tmp`), `Environment=TMPDIR=/var/lib/agent-platform/place`, `ReadWritePaths=/root/workspace /var/lib/agent-platform/place`, `MemoryHigh=384M`, `MemoryMax=512M`, R52 confinement lines | `/etc/systemd/system/ap-place.service` |
| `ap-place.timer` | Starts `ap-place.service` daily at 21:15 UTC (`OnCalendar=*-*-* 21:15:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-place.timer` |
| `ap-shelf.service` | Daily `scripts/ap-shelf pass` (`specs/ap/shelf.md` R22, R24): moves what its gate lets go to `gdrive-lifecycle:shelf/`, encrypted, and deletes a unit here only after its copy was read back and proved equal; at most 10 GB a day, nothing from 04 to 13 UTC (`Type=oneshot`, `Slice=night.slice`, `Nice=19`, `IOSchedulingClass=idle`, `MemoryMax=2G`, `TimeoutStartSec=14400`, `Environment=ONT_ROLE=verifier`, R52 confinement lines) | `/etc/systemd/system/ap-shelf.service` |
| `ap-shelf.timer` | Starts `ap-shelf.service` daily at 19:50 UTC (`OnCalendar=*-*-* 19:50:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-shelf.timer` |
| `ap-wall-count.service` | Nightly `scripts/ap-wall-count` (`specs/ap/wall-count.md`): counts the full names of one academy in the directories of the other and prints numbers only; exit 1 when a number rose above the accepted one, 2 when there is no whole count (`Type=oneshot`, `Slice=night.slice`, `Nice=19`, `IOSchedulingClass=idle`, `MemoryMax=512M`, `TimeoutStartSec=3600`, no `ONT_ROLE`, `PrivateNetwork=yes`, `ProtectSystem=strict`, `ProtectHome=read-only`, `ReadWritePaths=/var/lib/agent-platform/private`, `InaccessiblePaths=-/var/lib/studio`, R52 confinement lines) | `/etc/systemd/system/ap-wall-count.service` |
| `ap-wall-count.timer` | Starts `ap-wall-count.service` daily at 20:30 UTC (`OnCalendar=*-*-* 20:30:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-wall-count.timer` |

The build lock is one file for every repository of the host, `/var/lib/agent-platform/build.lock`: the `check` of each repository and the installers that build (`scripts/install-ap.sh` and `engine/scripts/install-ont.sh` here) take it. The `check` of `academy-tools` also makes its fixture directory beside the lock, so a directory `edu-check.*` under `/var/lib/agent-platform` belongs to a running check of that repository and is removed when it ends.

`ap deliver` installs `ap` and `content/`, the engine `ont` of `engine/` and the work schema, with the member `etc` the host's configuration files through the installer of `host/` (section "The configuration files"), and the unit files of this directory (section "The unit files"); `deliver.json` and the drop-ins stay by hand. The service relies on systemd's default search path for `cargo`, `git`, `flock` and `ont` (on the host these files are written for, `/usr/bin/cargo`, the rustup proxy, answers in a system service with only `HOME=/root`); on a host where `cargo` lies elsewhere, add the drop-in `/etc/systemd/system/ap-deliver.service.d/path.conf` with the lines `[Service]` and `Environment=PATH=<the directory of cargo>:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin`.

## Enable

From a clean checkout of the merged commit, as root:

```sh
install -m 0644 deploy/ap-deliver.service deploy/ap-deliver.timer /etc/systemd/system/
install -d -m 0755 /etc/agent-platform
ap deliver check < deploy/deliver.json && install -m 0644 deploy/deliver.json /etc/agent-platform/deliver.json
systemctl daemon-reload
systemd-analyze verify /etc/systemd/system/ap-deliver.service /etc/systemd/system/ap-deliver.timer
systemctl enable --now ap-deliver.timer
systemctl is-enabled ap-deliver.timer
```

On a host that is up longer than ten minutes, `enable --now` starts the first run at once (`OnBootSec` has passed). Read its end as in "Read the state" below. This first enable on a new host is by hand; from then on each install keeps the two files at the installed commit like every other unit file of this directory (section "The unit files").

## The unit files

`ap deliver` installs the unit files of the commit it installs (`specs/ap/deliver.md` R48 to R51): every `deploy/*.service` and `deploy/*.timer`, read from the clone's objects. There is no list: a unit that adds a timer adds its two files and edits nothing shared, and a commit that removes a timer or standalone service retires it on forward install (`systemctl disable --now` before removing the unit files). In the call whose read finds the pair at the tip it installed, before the attempt's close, each file whose bytes differ from the host's copy under `/etc/systemd/system` (the variable `AP_UNIT_DIR`) is written through a temporary name with mode 0644; then `systemctl daemon-reload`, `enable --now` of a timer or standalone `[Install]` service new to the host (and `is-enabled`, which must answer `enabled`), and `try-restart` of a changed timer or standalone `[Install]` service (and `try-restart ont-serve.service` after an engine or schema update). A host copy whose bytes no commit of the installed chain had (an edit by hand), a link or a directory is left as it is and reported `host_differs`. A Lead's rollback that ends `installed` restores the files of the commit it goes back to, and removes a file only the undone commit had (a timer after `systemctl disable --now`). Nothing else under the directory is touched: no drop-in `<name>.service.d/`, no unit this directory does not name. The step never changes the call's end, outcome or exit. A step a killed call missed is made up by the next install, and a file a Lead removed is written again and its timer enabled: to keep a timer off, disable it and leave its files in place (each "Undo" below).

Where a Lead reads the result. The record of each call is one line of `journalctl -u ap-deliver.service -o cat` (the service's standard output goes to the journal), with the member `units`: one row per file, `{"name","before","after","result","enabled"}` (the SHA-256 of the host's copy before and after the step, `same`, `written`, `removed`, `host_differs` or `failed`, and for a timer the step enabled whether `is-enabled` answered `enabled`). The code is the property `code` of the attempt in the store, read with `ont get` as "After `failed`" below reads an attempt (the record's `install` is its id); the view `installs` has no column for `code`. It is the first installer's code, else `units_failed`, else `units_host_differs`.

```sh
journalctl -u ap-deliver.service -o cat | grep '"units":\[' | tail -n 1      # the record of the last call that ran the step
python3 -I -c 'import json, sys; print(json.dumps({"id": json.loads(sys.argv[1])}))' '<the record'"'"'s install>' | ont get   # the attempt, its property code
```

`last.json` holds `units` only until the next call replaces it, about ten minutes later, and no exit, detector or status line shows a `units_failed`: read the journal or the store.

- `units_host_differs`: compare the host's copy with the installed commit's file, `git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:deploy/<name> | diff -u - /etc/systemd/system/<name>`. Then keep the hand edit as a drop-in `/etc/systemd/system/<name>.d/<file>.conf`, or copy the installed commit's file over it by hand (`git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:deploy/<name> > /etc/systemd/system/<name>`, then `systemctl daemon-reload`); after that the next install manages the file.
- `units_failed`: read the row and `systemctl status <name>`. The next install writes again what is not at its tip's bytes.

What stays by hand: the first enable of `ap-deliver.service` and `ap-deliver.timer` on a new host (section "Enable"), `/etc/agent-platform/deliver.json`, the drop-ins `<name>.service.d/`, `ap watch --record-login` (section "The watch") and `tailscale serve` (section "The status page"). `scripts/backup-store.sh` is installed automatically by `ap deliver` to `/usr/local/lib/agent-platform/backup-store.sh` (mode `0755`, `AP_LIB_DIR`; `crates/ap/src/deliver.rs`), and by hand only before the first delivery on a new host (section "The store's backup").

## The runners

`ap deliver` also installs the five scripts of the commit it delivers (`specs/ap/deliver.md` R77 to R79, R92): `scripts/ap-adhoc-run`, `scripts/ap-batch-claude`, `scripts/ap-batch-vertex`, `scripts/ap-dashboard-feed` and `scripts/ap-observatory-page`, read from the clone's objects (blobs of mode 100755 only), to the directory of the target `ap` (`AP_INSTALL_DIR`, `/usr/local/bin`), together with `schemas/lifecycle-arch-snapshot-v1.schema.json` (blob of mode 100644 only) under `AP_SHARE_DIR` (`/usr/local/share/agent-platform`, directory ensured mode `0755`), so that `ap-adhoc-run --help`, `ap-batch-vertex describe` and `ap-batch-claude describe` by name on `PATH` are the merged runners and the confined services keep `ProtectHome=yes`. The step runs in each call that ends `installed` or `current` (after the configuration step and before the checkouts) and in a Lead's rollback that ends `installed` (it installs the scripts and schema of the commit rolled back to), under `AP_INSTALL_LOCK` (`/run/lock/ap-install.lock`, taken without waiting). A file is written, through a temporary name with mode 0755 (0644 for the schema), when the host has none, or its bytes are those of the delivered commit with another mode, or its bytes are those of the file at the commit the call came from or at any commit of that commit's first-parent chain; a host copy with any other bytes, a link or a directory is left as it is. `ap-dashboard-feed` and its schema resolve and install symmetrically (neither is written if either cannot sync; a failed feed write after updating the schema best-effort restores the prior schema or removes a newly created one), and `ap-observatory-page` writes `<state>/observatory-page.restart-pending` before replacing the binary and removes it only after `systemctl try-restart ap-observatory-page.service` succeeds or the unit file is absent. The step never changes the call's end, outcome, code or exit, and it removes no host file (apart from best-effort removing a newly created schema on a failed paired feed write). So the first call of a merged `ap` after the merge's delivery (the timer's next run, about ten minutes) writes the scripts and schema; in those minutes a session whose `describe` by name exits non-zero calls the script in the delivery clone, `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/<name> describe`.

Where a Lead reads the result, for every end: the member `scripts` of the record (`journalctl -u ap-deliver.service -o cat | grep '"scripts":\[' | tail -n 1`): one row per runner and schema, `{"name","before","after","result"}` (the SHA-256 of the host's copy before and after the step), with the result `same`, `written`, `host_differs` (the host's copy is a hand edit, a link or a directory: compare it with `git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:scripts/<name>` for the five runners under `AP_INSTALL_DIR` (`/usr/local/bin`), or `git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:schemas/lifecycle-arch-snapshot-v1.schema.json` for the schema under `AP_SHARE_DIR` (`/usr/local/share/agent-platform`), then copy the installed commit's file over it by hand with mode 0755 for a runner or mode 0644 for the schema, or leave it), `absent` (the delivered commit has no 100755 blob for a runner, or no 100644 blob for the schema), `busy` (the lock was held; the next call tries again) or `failed` (the clone could not answer, or the write or the read-back failed; the next call tries again). `scripts` is null when the step did not run. The step sets no code, so no attempt, exit or detector shows its result: read the rows. Check by hand that the host's copy is the delivered commit's: `sha256sum /usr/local/bin/ap-batch-*` against `git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:scripts/<name> | sha256sum`, and `ap-batch-vertex describe` exits 0 with `source` `tool`.

Each `deploy/*.service` carries the confinement lines of `specs/ap/deliver.md` R52 in `[Service]` (`NoNewPrivileges=yes`, the `Protect*` lines, and `ProtectSystem=full`, except `ap-pc-memory.service`, `ap-observatory-record.service`, `ap-observatory-page.service`, `ap-login-alarm.service`, `ap-morning.service` and `ap-place.service`, which carry `ProtectSystem=strict`, and `ap-deliver.service`, which writes `/usr/local/bin` and `/etc/systemd/system`). They reach the host like any change of a unit file. A service that fails under them is repaired by a Lead's rollback call or by a merge, called from a session (section "A Lead's call"): a Lead's call does not run under the unit's lines.

## Read the state

```sh
systemctl is-enabled ap-deliver.timer        # enabled: the timer runs
systemctl is-failed ap-deliver.service       # failed: the last run exited 3, 4 or 5
systemctl list-timers ap-deliver.timer       # the next run
python3 -m json.tool /var/lib/agent-platform/deliver/last.json
printf '{"view":"installs","args":{}}' | ont render   # the first row is the newest attempt
```

`journalctl -u ap-deliver.service` shows a waiting run by its stderr JSON line `{"at":"<UTC RFC 3339, to the second>","waiting":"build_lock","seconds":480}`. The request's `build_wait_seconds` bounds that wait; a free lock prints no waiting line. The run keeps the deliver lock while waiting, so another call refuses `busy`. The final answer still goes to stdout as one line.

A run that exited 3 because of `attempt_running` (an attempt is `running` that a call could not settle: a dead rollback at neither commit, a clone that cannot answer, a close the store did not apply) keeps the service failed until a call settled that attempt; a Lead's own request ends the same way with exit 2.

`last.json` is the record of the last call (`end`, `code`, `detail`, `at`, `by`); what each end asks of a Lead is in `crates/ap/README.md`, "What a Lead does after each end".

## The engine and the schema

On every call (`crates/ap/README.md`, "The engine and the schema"), a merge that changes `engine/` is followed by a run that installs the engine of `engine/` of the tip and ends (section "An engine change"); the next run installs `ap` and `content/`. A merged higher version of `ontology/work.schema.json` is followed by a run that takes `ont backup`, installs the schema from the clone of this repository and, when the tip holds an executable `ontology/migrate`, runs it with the store's path and the two versions, guarded by the marker `/var/lib/agent-platform/deliver/migrate.pending`. The engine's build is a cold one: such a run lasts up to the service's hour.

```sh
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["target"], r["end"], r["code"], r.get("schema"))'
cat /var/lib/agent-platform/deliver/migrate.pending 2>/dev/null   # an owed migration, when the file exists
ont --version                                                      # the engine's revision
```

`schema_install_failed` and `migrate_failed` end a run with exit 4 and keep the service failed. A marker that cannot clear: stop the timer, run the corrected `ontology/migrate` by hand with the store's path and the marker's two versions, read the result, remove the marker, start the timer.

Undo: an installed engine goes back with its own rollback, with the timer stopped: `bash /var/lib/agent-platform/deliver/lifecycle-platform/engine/scripts/install-ont.sh rollback` ("An engine change"); an engine a Lead rolled back by hand stays rolled back, since the timer installs an id at most once (`attempt_exists`), until a Lead's call installs forward. The member `engine` no longer switches this step off: every call installs an engine or a higher schema the tip names. A schema is repaired by a higher version, installed forward; delivery never restores the store from a backup.

## Roles

Each service that applies to the store or reads it with a role has one line `Environment=ONT_ROLE=<role>` (`specs/ap/roles.md` R4): `ap-deliver` `deliver`; `ap-watch`, `ap-watch-settings`, `ap-quota-feed`, `ap-credit-feed`, `ap-cloud-cost` and `ap-bypass-audit` `watch` (the cloud-cost programs read credit pools; at gate close, `gate.py`, started by `watch.py`, drops `ONT_ROLE` and `ONT_AGENT` and claims `lead` in its requests (`set_hold`, `upsert_credit_pool`)); `ap-measure-sessions` `measure`; `ap-restore-drill` and `ap-restore-drill-academy` `measure` (each records an `eval_run` via `record_eval_run`); `ap-storage-check` `verifier` (read-only `ont describe`); `ap-observatory-record` `verifier` (read-only `ont log`, `ont search`, `ont get`); `ap-morning` `verifier` (read-only `ont search`, `ont around` and `ont log`); `ap-shelf` `verifier` (read-only `ont search` and `ont get`; the program drops the role); `ap-observatory-page` `none` (calls no `ont`; `none` is a role that `deploy/roles.json` does not list, so the engine refuses a call in a role-checked domain that names no other role, `specs/ap/observatory-page.md` R14); `ap-merge` and `ap-merge@` `train` (`specs/ap/merge.md` R3); `ap-battery-guard` `watch` (`scripts/ap-battery-guard`; drops `ONT_ROLE` and `ONT_AGENT` and claims `lead` only for `set_hold` on host `pc`, matching `ap-cloud-cost` `gate.py`); `ont-backup.service`, `ont-serve.service`, `ap-disk-series.service`, `ap-live-copy.service`, `ap-private-copy.service`, `ap-pupil-terms.service`, `ap-pupil-texts.service`, `ap-load-series.service`, `ap-pc-memory.service`, `ap-dashboard-feed.service` and `ap-login-alarm.service` have none (`ont serve` authenticates remote peers over Tailscale and never inherits server `ONT_ROLE`; `ap-disk-series.service`, `ap-load-series.service` and `ap-pc-memory.service` do not invoke `ont`; `ap-dashboard-feed.service` invokes no `ont` and calls only `kcpalantir_feed.read_snapshot()` as PG17 role `kcpalantir_ro`; `ap-login-alarm.service` never calls the store, neither `ont` nor PostgreSQL). It is the role of the service's function calls and of a program it runs that is not `ap`; `ap` names its own role in each apply (R3). The roles of the grants, and `academy` (the role of the Academy's domain, for `uid:0` alone), are those of `deploy/roles.json`, `{"principals":{"ts:park-kyungchan@github":["lead"],"uid:0":[...]}}`, the file the engine reads beside the store (`/var/lib/ontology-platform/ont/roles.json`, mode 0644): without it every claimed role is refused `role_not_admitted` (`roles_file_absent`) and every apply with no role `not_granted`.

A call of `ap deliver` installs a moving engine before running the roles step (`specs/ap/deliver.md` R42, R67, R58), so forward-only `roles.json` forms (such as `ts:` principals) wait until the new engine is installed and never brick an older engine; in that engine-move call the record's `roles` is `null` (R59). When the engine already names the tree id of `engine/` of the tip, `ap deliver` compares the blob `deploy/roles.json` of the tip with the host's file after the marker and before the schema and the pair (R58): equal bytes are `same`, a differing regular file is kept beside it as `roles.json.before-<12 hex>` and the tip's bytes are written (`written`), no blob at the tip is `absent`, and an entry that is not a regular file, or any failure, ends the call `roles_install_failed` (exit 4, `detail` `{"path"}`) with neither schema nor pair installed. The record's member `roles` is `{"before", "after", "result"}`. A change of the host's roles file by hand is put back only by the next merge's delivery (deliver.md R39, R58): the call that ends `current` does not look at it. No rollback of it is built: from the kept copy by hand (`install -m 0644 roles.json.before-<12 hex> roles.json` in that directory, read back by `sha256sum`).

Read the state of a delivery's roles step:

```sh
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["end"], r["code"], r.get("roles"))'
```

## The first delivery of roles

The `ap` installed before this merge sends no role and puts no roles file, and the schema of this merge refuses an apply with no role, so the first delivery is the Lead's, by hand, in this order:

1. Stop every timer of `deploy/` but `ont-backup.timer` (`systemctl stop ap-deliver.timer ap-watch.timer ap-route.timer ap-clause.timer ap-resource.timer ap-quota.timer ap-measure.timer ap-measure-sessions.timer ap-api-nightly.timer ap-api-weekly.timer`), and read that no service of them runs.
2. Install `deploy/roles.json` of the merge at `/var/lib/ontology-platform/ont/roles.json` (owner root, mode 0644: `git -C <clone> show <merge>:deploy/roles.json` into a temporary name of that directory, then `mv`), and read it back by `sha256sum` against the blob.
3. Run `ONT_ROLE=deliver ap deliver < /etc/agent-platform/deliver.json` twice back to back, as the delivery of the schema 21 did (deliver.md R42 to R44): the first call installs the engine of the tip (its record's `target` is `/usr/local/bin/ont`), the second, at once after it, the schema and the pair; its record names the pair at the merge, `schema` `{"from": 21, "to": 22, ...}` with `migrate` `ok` and `roles` `same`. The `ap` before the merge sends no role in its applies; the engine takes the role of the environment when the body has none (engine action.md R12), so `ONT_ROLE=deliver` makes the applies of the second call after the schema step (`start_install`, `close_install`) claim `deliver`, which the grant holds. If the second call ends `store_refused` with `not_granted` or `role_not_admitted`, read the record and put the file back (point 2) before the call is run again.
4. Start the timers stopped in point 1, and read `systemctl list-timers` and the next pass of each.

The undo: the schema is not lowered (deliver.md R40). A role refused for want of the file (`role_not_admitted`, `roles_file_absent`) comes back when the file is put back: point 2 again.

## A train landing

A commit that the merge train landed was built by its own hosted run, and delivery installs those binaries instead of compiling (`specs/ap/deliver.md` R87 to R89). `last.json` says so in the member `release`: `source` is `train`, or `build` with the reason in `why`. To turn it off, land a change that sets `deliver.train_release` to `false` in `host/etc/agent-platform/policy.json`: this host builds that commit and every later one itself. The refusal `release_differs` installs nothing and opens an urgent finding: read the run and the artifact that `detail` names before anything else.

## An engine change

The engine is built, checked and delivered from `engine/` of the same commit as everything else (`specs/ap/deliver.md` R66 to R70, `specs/ap/check.md` R25, R26); it is the one rule, and no other file of a tree names an engine (a file of the retired pin that an older commit still holds is not read). The engine's identity is the Git tree id of `engine/` at the commit, which its `--version` prints as `ont <version> <id>` (`engine/crates/ont/build.rs`: `ONT_TREE_ID`, else Git at the top level when `engine/` is unmodified, else `unknown`). A merge that does not touch `engine/` keeps the id, so nothing is rebuilt.

Made: change `engine/` in the pull request that needs it, with the schema and `ap` when they follow; there is no pin to move. `engine/` is a protected tree (`units.approval.guarded`): delivery installs its build as root.

Checked: `./check` reads the id (`git ls-tree HEAD -- engine`) and takes the engine in this order (`ci/engine.sh`): a file `<dir>/ont-<id>`; the `ont` on PATH, else `<dir>/ont`, when its `--version` names the id (so the host's delivered engine and the PC account's pushed engine serve every worktree without a build); else one build of `engine/` into `${CARGO_TARGET_DIR:-$PWD/target}/engine-tree/build`, after which `./check` also runs the engine's steps (`./check engine`: rustfmt, clippy and the tests of the workspace `engine/`, its trace of `engine/specs/ont/`, the test of its installer). A modified `engine/` is always built, prints `unknown`, and the build of `ap` stops `engine_differs` until the change is committed: commit, then run `./check` again. In CI each job restores the engine cached by the id (or builds it once) and puts it on PATH; the job `engine`, beside `lint` and `test`, runs `./check engine` when the change touches `engine/`. When `engine/` is unmodified, an engine installed on this host names its id and the PC's `ont` does not, `ap check` renews the PC's engine first, or waits for the delivery that does (`pc_engine_differs`); every other call is placed by reachability and memory, and on the PC the fetch brings `engine/Cargo.lock`'s dependencies too and `./check` builds `engine/` in the worktree's target when the account's `ont` does not name the id (`specs/ap/check.md` R18, R19, R25, R44).

Delivered: the first call after the merge finds the installed engine's id is not T's id of `engine/`, installs the engine from this repository's clone at T (`engine/scripts/install-ont.sh install <T>`: `git archive <T> engine`, built with `ONT_TREE_ID`, its `--version` read back; no second clone, no fetch, no ancestor test: the review that accepted T accepted its engine) and ends; the next call installs `ap` and `content/` of the same T. Two records:

```sh
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["target"], r["end"], r["to"], r["install"])'   # /usr/local/bin/ont installed <id> ..., then /usr/local/bin/ap installed <T> ...
git -C /var/lib/agent-platform/deliver/lifecycle-platform rev-parse <T>:engine                                                                   # <id>
ont --version                                                                                                                                 # ont <version> <id>
```

The engine attempt names this repository and the id as its `commit`. Rollback of the engine, with the timer stopped: `bash /var/lib/agent-platform/deliver/lifecycle-platform/engine/scripts/install-ont.sh rollback` (it restores the binary installed before, whichever rule installed it). A tree without `engine/` is refused `engine_missing`. The PC: delivery's plain copy (R62) sends the host's engine once a closed `installed` local attempt at the id carries a 40-hex `head` and a complete `review`; the user's own account runs `scripts/pc-pull.sh`, which builds `engine/` of the pulled commit (R70) and skips the build when its `ont` already names the id.

## The configuration files

With the member `etc` (`specs/ap/deliver.md` R53 to R57, R71 to R74) the host's configuration files follow a reviewed tree; today that is `/etc/agent-platform/policy.json`, the policy of models and accounts that `ap run` enforces. Its source is `host/etc/agent-platform/policy.json` of this repository: a change of the policy, and of the code that reads it, is one merged unit here, and the next run of the timer installs both. In each call that ends `current` or `installed` and is no rollback, after every other step and before the checkouts, delivery, when `etc` names this repository (`deploy/deliver.json`):

1. takes E, the tip T the call delivered, and F, the last tip a call of this kind recorded (`/var/lib/agent-platform/deliver/etc.tip`, written by every such call and kept by a call that refuses or rolls back); it makes no second clone, fetches nothing and judges nothing of its own (T's chain was judged for the pair);
2. checks its clone `/var/lib/agent-platform/deliver/lifecycle-platform` out at T when its `HEAD` is not T, and runs from it `bash host/scripts/install-etc.sh check <T>`, and unless that answered `same` for a T equal to F, `install <T>` and `check <T>` again. The installer reads `host/etc/agent-platform/policy.json` of T from the clone's objects (the clone has no remote), judges every main merge since its own record (`/var/lib/agent-platform/etc/installed`) by the reviews of this repository, runs `ap policy check` on the new bytes, and writes nothing when the host already holds them; else it keeps the replaced file under `/var/backups/agent-platform-etc/` and writes only its own target.

An `etc` that names any other repository is refused `invalid_input` (field `etc`). Delivery writes no configuration file itself, adds nothing to the installer's environment, passes no `--past` and never calls its `rollback`. The step changes no end, code or exit of the call.

Set the member in the host's request once, after delivery installed an `ap` that knows it (`ap deliver check` refuses `etc` with `invalid_input` before; an `ap` before R71 refuses an `etc` that names this repository). The same block moves an `etc` of the operations repository to this repository; the installer's record then names a commit of the operations repository, which the merge that imported its history into `host/` holds through its second parent, so the first call installs T forward (`specs/ap/deliver.md` R74). Read the next call's record back: `etc.result` `installed`, `etc.code` null, the host's policy sha256 equal before and after; from the call after it `same`. This is not the command of "Enable": that one replaces `/etc/agent-platform/deliver.json` whole, and the host's request holds members `deploy/deliver.json` does not (`checkouts`, which delivery and the watch's family `checkout` need). From a clean checkout of the merged commit, as root, the block below changes only the member `etc`, keeps the present file as `deliver.json.before-etc`, checks the new one, installs it with mode 0644 and prints the member names of the installed file:

```sh
python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); r["etc"] = json.load(open(sys.argv[2]))["etc"]; open(sys.argv[3], "w").write(json.dumps(r, indent=2) + "\n")' \
  /etc/agent-platform/deliver.json deploy/deliver.json /etc/agent-platform/deliver.json.new
ap deliver check < /etc/agent-platform/deliver.json.new &&
  cp -p /etc/agent-platform/deliver.json /etc/agent-platform/deliver.json.before-etc &&
  install -m 0644 /etc/agent-platform/deliver.json.new /etc/agent-platform/deliver.json &&
  rm /etc/agent-platform/deliver.json.new
python3 -I -c 'import json; print(sorted(json.load(open("/etc/agent-platform/deliver.json"))))'
```

Where a Lead reads the result: the member `etc` of the record, one line of `journalctl -u ap-deliver.service -o cat` (`last.json` until the next call), `{"repository","from","tip","result","code","detail"}`, and its rows `etc-check` and `etc` of `installers` (exit and code of each run). The installer's kept copies lie under `/var/backups/agent-platform-etc/`; a Lead puts one back by hand, with the timer stopped, through the installer's `rollback <kept file>`.

```sh
journalctl -u ap-deliver.service -o cat | grep '"etc":{' | tail -n 1        # the record of the last call that ran the step
```

What follows each result, read with its `code`:

- `installed`: the tip is on the host and read back by the installer's own `check`.
- `same`: the host already was at the tip. With the code `not_forward` it is the normal answer of the first call of a clone new to delivery when the installer's own record already names the tip.
- `differs`: the host's file is not at the tip; only `code` tells the states apart. `not_forward`: a hand edit of the host's file while the tip has not moved; `target_changed`: a hand edit when the tip has moved; in both the installer refuses to overwrite the file: compare the edit with the tip's file, then make the change a unit of `host/etc/` or put the kept copy back. `verify_failed`: `ap policy check` refuses the tip's bytes, on every call until a merge repairs them. `not_accepted` as a code: the installer's own accepted check, which walks from its own record and also wants the review's pull request number to be the merge's.
- `not_accepted` as a code of this repository's installer, or `tree_differs`: a merge from the installer's record up to T cannot pass (`specs/ap/deliver.md` R74). The hand path, with the timer stopped: in delivery's clone at T, `cd /var/lib/agent-platform/deliver/lifecycle-platform && bash host/scripts/install-etc.sh install <T> --past <merge>:<reason>`, then `bash host/scripts/install-etc.sh check <T>` (exit 0); then start the timer, and the next call answers `same`.
- `fetch_failed`: the clone could not be checked out at T, or the call had no tip; the next call tries again.
- `failed`: the first `check` refused or did not start (its code, `busy` for the installer's lock), or the last `check` did not answer; the next call tries again.

What the step leaves and what holds it back. `install` of `host/scripts/install-etc.sh` keeps a copy under `/var/backups/agent-platform-etc/` only when it writes; nothing prunes them. The step runs only after an end `current` or `installed`: a refusal of agent-platform's own delivery (`not_accepted`, `suppressed`, `held_by_rollback`, `pair_differs`, `build_busy`) holds the configuration back too; no `drift` finding of the configuration files opens from a refused tip, and the finding `end ...` of the detector `delivery` is the signal. A hand edit of the host's file is a `drift` finding of the watch within one pass (section "The watch").

Undo: remove only the member `etc` from the host's request, a copy kept and `ap deliver check` first; then the file `etc.tip` may be removed. The configuration files stay as the installer last wrote them.

```sh
python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); r.pop("etc", None); open(sys.argv[2], "w").write(json.dumps(r, indent=2) + "\n")' \
  /etc/agent-platform/deliver.json /etc/agent-platform/deliver.json.new
ap deliver check < /etc/agent-platform/deliver.json.new &&
  cp -p /etc/agent-platform/deliver.json /etc/agent-platform/deliver.json.with-etc &&
  install -m 0644 /etc/agent-platform/deliver.json.new /etc/agent-platform/deliver.json &&
  rm /etc/agent-platform/deliver.json.new
python3 -I -c 'import json; print(sorted(json.load(open("/etc/agent-platform/deliver.json"))))'
rm -f /var/lib/agent-platform/deliver/etc.tip
```

## The PC checks engine

With the policy's `hosts.pc` (a timer request) or the member `pc` (`specs/ap/deliver.md` R60 to R63), after every call that ends `current` or `installed` and is not a rollback, delivery copies the host's installed `ont` binary over `tailscale ssh` to the PC checks account (`apcheck@ap-checks`) and, with the member `pc_stage`, the same bytes to the PC stage account (`apstage@ap-stages`, bin `/home/apstage/.cargo/bin/ont`, host `pc-stage`), and nowhere else on the PC: the SSH users are `apcheck` and `apstage`, and `ap` refuses any other (`root` included). It writes no `install` object (`install: null`), keeps no `.before-<12 hex>` backup, verifies digest and `--version` on the temporary file before atomic rename, and checks that the newest closed `installed` local attempt at the pin carries a 40-hex `head` and complete `review` (`not_accepted` otherwise). An offline PC ends the `pc` step `unreachable` and never changes the VPS call's `end`, `code` or exit.

The push target of the checks account is `hosts.pc.ssh` of `/etc/agent-platform/policy.json`, so `deploy/deliver.json` has no member `pc`. A host's request that still has the member wins over the policy. Remove it once, after delivery installed an `ap` that reads the policy (keeping the other members):

```sh
python3 -I -c 'import json, sys; r = json.load(open(sys.argv[1])); r.pop("pc", None); open(sys.argv[2], "w").write(json.dumps(r, indent=2) + "\n")' \
  /etc/agent-platform/deliver.json /etc/agent-platform/deliver.json.new
ap deliver check < /etc/agent-platform/deliver.json.new &&
  cp -p /etc/agent-platform/deliver.json /etc/agent-platform/deliver.json.before-pc-policy &&
  install -m 0644 /etc/agent-platform/deliver.json.new /etc/agent-platform/deliver.json &&
  rm /etc/agent-platform/deliver.json.new
python3 -I -c 'import json; print(sorted(json.load(open("/etc/agent-platform/deliver.json"))))'
```

Read the state in `last.json` or the journal (`r.get("pc")`: `host`, `target`, `from`, `to`, `sha256`, `install`, `result`, `code`). Undo: copy `deliver.json.before-pc-policy` back after checking it with `ap deliver check`. A Lead's call (with `by`) pushes to the PC checks account only when its request has the member `pc`, as for `cloud`; the next timer call pushes.

Add the member `pc_stage` of `deploy/deliver.json` to the host's request after checking it with `ap deliver check`, and read back with `tailscale ssh apstage@ap-stages /home/apstage/.cargo/bin/ont --version`, as `host/deployments/pc-stage-account/README.md` ("The engine and the authors' cargo") says.

The user's own account on the PC is never pushed to from the VPS; the user updates their own `ap` and `ont` binaries by running `scripts/pc-pull.sh` directly on the PC (`specs/ap/deliver.md` R64).

## The PC: checks and verifier looks

The user let the local PC take `ap check` again (request `act-rq-8b0e561d`), and then verifier looks too (request `act-rq-af81bf13`, 2026-12-02). The hold `act-rq-447e57f0` on host `pc` stays until the delivery that installs this policy; the Lead lifts it after that delivery. Only a verifier look can run on the PC: `specs/ap/run.md` R57 admits `host` `pc` only for a Claude look of `role` `reviewer` and `ont_role` `verifier`, so no implementer, fixer, writer or page look runs there. So `host/etc/agent-platform/policy.json` keeps `hosts.pc` (`ssh`, `work` and `busy_load`) and holds the member `stages` inside it again:

```json
"stages": {
 "ssh": "apstage@ap-stages",
 "work": "/home/apstage/work/ap-stages"
}
```

The readers of `hosts.pc.stages`, none of them changed by this:

- `ap check` and its door (`specs/ap/check.md` R4, R16, R20) validate `stages` by R16 and otherwise ignore it: they place a check on the PC's checks account when the PC answers and is free, else here, as before.
- A look of `ap run` with `host` `pc` (`specs/ap/run.md` R57 to R59) probes the stage account `apstage@ap-stages` and runs on the PC under `/home/apstage/work/ap-stages`, or here with the reason its probe gives.
- Delivery (`specs/ap/deliver.md` R60 to R63) works as before: it pushes `ont` to the PC checks account only, never to the stage account (section "The PC checks engine").

The compaction windows: by request `act-rq-69b5b2d2` the policy sets `reviews.compact_window` and `reviews.compact_percent` (`specs/ap/run.md` R5), so review looks compact automatically at their configured window and percent: the CLI starts with `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` in the `env` of its settings (`specs/ap/run.md` R12). Two limits hold:

- A Claude look uses `reviews.compact_window` and `reviews.compact_percent` when configured; the policy has no window by model. `fable` is retired from `models.allowed`, `reviews.models`, and `api.jobs`; `sonnet` remains in `models.allowed` (not in `reviews.models`, which admits only `opus`), and Anthropic Batch API IDs `claude-haiku-5-5`, `claude-sonnet-5-6`, and `claude-opus-5-6` appear in `api.jobs` for `ap-batch-claude`. Note `ap gate merge` is retired (`specs/ap/merge.md#R16`).
- By request `act-rq-69b5b2d2`, the policy sets `units.compact_window` and `units.compact_percent` (500000 and 90; `specs/ap/policy.md` R12); a stage on `agy` gets neither.

The way off, when the user says looks may no longer run on the PC:

1. A unit removes `stages` from `hosts.pc` of `host/etc/agent-platform/policy.json`; `ap policy check host/etc/agent-platform/policy.json` exits 0 on its head.
2. After its merge, delivery installs the policy (section "The configuration files"); read back `/etc/agent-platform/policy.json`.
3. Until that delivery, the Lead puts a hold on host `pc`, which keeps the looks off the PC in the time between.

## A Lead's call

A Lead's install and a Lead's rollback take the host's request with `by` and `reason` added (and `rollback: true` for a rollback):

```sh
python3 -I -c 'import json, sys; r = json.load(open("/etc/agent-platform/deliver.json")); r.update(by=sys.argv[1], reason=sys.argv[2]); print(json.dumps(r))' '<session id>' '<reason>' | ap deliver
python3 -I -c 'import json, sys; r = json.load(open("/etc/agent-platform/deliver.json")); r.update(by=sys.argv[1], reason=sys.argv[2], rollback=True); print(json.dumps(r))' '<session id>' '<reason>' | ap deliver
```

After a rollback, and after an end `failed_restored` or `failed`, the timer installs nothing until a Lead's install call ended `installed`.

## An installer by hand

The installer scripts take no deliver lock. Stop the timer BEFORE calling `scripts/install-ap.sh` or `scripts/install-content.sh` by hand, and wait until a run that is going on has ended:

```sh
systemctl stop ap-deliver.timer
systemctl is-active ap-deliver.service       # until it answers inactive or failed, not activating
```

Start it again afterwards: `systemctl start ap-deliver.timer`.

## After `failed`

An end `failed` leaves the pair at no single commit, and every later request refuses `pair_differs`. The timer's runs then exit 3 and keep `ap-deliver.service` failed: a pair at no one commit is never repaired by waiting. Each such run replaces `last.json` with its refusal, whose `detail.install` names the failed attempt (`detail` is null when the call found none: the snippet below then reads the newest attempt of the target from the store, by `started_at`, and says so); the handles to restore (`from`, `rollback_content`, `rollback_binary`) are then that attempt's in the store. With the clone `C=/var/lib/agent-platform/deliver/lifecycle-platform`:

```sh
systemctl stop ap-deliver.timer
systemctl is-active ap-deliver.service       # until it answers inactive or failed
C=/var/lib/agent-platform/deliver/lifecycle-platform
python3 -I - <<'PY'   # from, rollback_content, rollback_binary: of the record, or of the attempt it names
import json, subprocess
def ont(verb, request):
    return json.loads(subprocess.run(['ont', verb], input=json.dumps(request), capture_output=True, text=True).stdout)
r = json.load(open('/var/lib/agent-platform/deliver/last.json'))
named = r.get('install') if r['end'] == 'failed' else (r.get('detail') or {}).get('install')
if named:
    a = ont('get', {'id': named})
    r = {k: v.get('value') for k, v in a['result']['objects'][0]['observations'][-1]['fields'].items()}
else:
    # `detail` is null: no attempt is named, so read the newest attempt of the target from the store.
    found = ont('search', {'object_type': 'install', 'limit': 1000})
    rows = [{k: v.get('value') for k, v in o['head']['fields'].items()} for o in found['result']['objects']]
    rows = [x for x in rows if (x.get('target') or {}).get('native_key') == '/usr/local/bin/ap']
    r = max(rows, key=lambda x: x['started_at'], default={})
    print('detail is null: the newest attempt of the target in the store, started', r.get('started_at'))
print({k: r.get(k) for k in ('kind', 'commit', 'from', 'rollback_content', 'rollback_binary')})
PY
git -C "$C" checkout --quiet --force --detach '<commit>'             # the scripts of the failed attempt's commit
bash "$C/scripts/install-content.sh" rollback '<rollback_content>'   # when it is not null
bash "$C/scripts/install-ap.sh" rollback '<rollback_binary>'         # when it is not null
ap --version                                                         # names <from>
git -C "$C" checkout --quiet --force --detach '<from>' && bash "$C/scripts/install-content.sh" check
```

The three commands a Lead runs by hand from the clone (`install-content.sh rollback`, `install-ap.sh rollback`, and for a null handle the forward install below) all run from one tree, the `commit` of the failed attempt, after the `git checkout` above. For a forward attempt that is the tree whose installers made the kept copies and whose `rollback-check` passed the tarball (`specs/ap/deliver.md` R18), the tree the command's own rollback of step 10 runs from (R29), and the store holds its accepting review (R25; `start_install` refuses a forward attempt without one); for a rollback attempt it is a commit that was installed before; and the forward install needs `HEAD` at the commit it installs (`scripts/install-content.sh` line 65). The final `check` line above checks out `<from>`, and `install-content.sh check` runs the script of `<from>` (which must already have the `check` verb) and also checks hook files and skill links, so it can print `differs` even when the files of `content/` match. No command of this file runs a script from a tree at a commit that no attempt of the store names.

A recorded `rollback_content` holds the tree of `from` and is a tarball `scripts/install-content.sh rollback` takes back: the command checked the archive against the manifest of `from`, and asked `install-content.sh rollback-check` of it, before it recorded it (`crates/ap/README.md`, "Delivery"), and records none when no tarball does. When a handle is null, that part cannot go back to `<from>`: bring the pair forward to `<commit>` instead, after checking out `<commit>` again (`git -C "$C" checkout --quiet --force --detach '<commit>'`, because the `check` line above left the clone at `<from>`); the forward path never reads `origin/main` by hand. `scripts/install-ap.sh` installs only the commit the clone's `origin/main` names (lines 237 to 243) and `scripts/install-content.sh` tests that the commit is an ancestor of it (line 67): when `git -C "$C" rev-parse refs/remotes/origin/main` does not print `<commit>`, first `git -C "$C" update-ref refs/remotes/origin/main '<commit>'` (the walk does the same, `scripts/test-deliver.sh` line 236; the next call's fetch moves the ref forward again). Then `CARGO_TARGET_DIR=/var/lib/agent-platform/deliver/target bash "$C/scripts/install-ap.sh" install '<commit>'` and `bash "$C/scripts/install-content.sh" install '<commit>'`, and read the pair against `<commit>` as above. When the attempt is still `running` (an end `unrecorded`), close it by hand as `crates/ap/README.md` says. Then a Lead's install call (above), and `systemctl start ap-deliver.timer`.

When a real rollback fails, `ap deliver` writes `"state": "rollback_failed"` to `/var/lib/agent-platform/deliver/deploy-state.json` and every later call exits 4 (`rollback_failed`) before fetching.
Read `/var/lib/agent-platform/deliver/deploy-state.json` (`python3 -m json.tool`) for `install_id`, `from_commit`, `target_commit`, `rollback_binary`, and `rollback_content`.
Stop `ap-deliver.timer`, restore the pair to one commit with the steps above, and confirm the attempt is closed in the store.
Once `ap --version` and `install-content.sh check` both match that commit, remove `/var/lib/agent-platform/deliver/deploy-state.json`, run a Lead's install call, and start `ap-deliver.timer`.
If you brought the pair forward to the current tip instead of restoring `from`, that Lead call ends `current` without lifting timer suppression (`suppressed`), so run another Lead install call at the next tip.

## Undo

Disable the timer, and wait until a run that is going on has ended; the files stay in place (a Lead's install writes an absent unit file again and enables its timer). A run stopped while it waits for the build lock has started no attempt and leaves the pair and store unchanged; the next call needs no repair of that wait. Do not stop a run while it installs: a killed call leaves an attempt `running` that the next call has to settle.

```sh
systemctl disable --now ap-deliver.timer
systemctl is-active ap-deliver.service       # until it answers inactive or failed, not activating
```

The unit files, `/etc/agent-platform/deliver.json` and the state directory `/var/lib/agent-platform/deliver` (the clone, the build directory, `last.json`) stay. A merge that changes `ap-deliver.timer` while it is disabled leaves it disabled (`try-restart` starts nothing).

## The store's backup

`scripts/backup-store.sh` backs up the Ontology store (`ont backup` on SQLite, keeping the newest three; on PostgreSQL, `ap-pg dump-hot` for `corpus` or `ap-pg dump-private` for a private database, tiered `8` recent / `24` hourly / `3` daily locally) and copies each new backup to an `rclone` remote, encrypted: the copy that goes to the remote is the backup encrypted with `gpg` to the public key of `recipient`, and the plain backup never leaves the host. Remote backups are append-only: this script never deletes anything in the remote. `ont-backup.timer` starts `ont-backup.service` every hour (`OnCalendar=hourly`, `Persistent=true`: a run missed while the host was off happens at the next boot); `ont-backup-academy.timer` does the same for `ont-backup-academy.service`. Both services are `Type=oneshot` in `agents.slice` with `TimeoutStartSec=1800` (30 minutes, so a hung upload ends and the next hourly run starts normally); `SuccessExitStatus` is not set, so a failed remote copy shows as a failed unit.

`ap deliver` installs `ont-backup.service`, `ont-backup.timer`, `ont-backup-academy.service` and `ont-backup-academy.timer` and enables the timers (section "The unit files"), and also installs `scripts/backup-store.sh` to `/usr/local/lib/agent-platform/backup-store.sh` (mode `0755`, `AP_LIB_DIR`, `backup_script` in `crates/ap/src/deliver.rs`, leaving `host_differs` on a hand edit). Before the first run on a new host, one hand step is the key: the decryption private key's home is Google Secret Manager secret `vps-store-backup-key-2026-12` in project `project-7a7ef156-6ea9-43dd-a46` (read by root's `gcloud`); the host keeps only the armored public key at `/etc/agent-platform/backup-recipient.asc` (OpenPGP fingerprint `D65227C97FD4CD808899A871F4D5746C67C55FDA`), and the private key is never persisted on disk outside an ephemeral `0700` directory under `/dev/shm` removed on every exit. Read the recipient back on the host: `gpg --show-keys --with-fingerprint /etc/agent-platform/backup-recipient.asc` lists one key that can encrypt (a `pub` line with fingerprint `D652 27C9 7FD4 CD80 8899  A871 F4D5 746C 67C5 5FDA` and an `[E]` subkey). Add `recipient` to `/etc/agent-platform/backup.json` before the script runs, else every run ends `recipient_missing` (exit 3; the local backup is still made). To install the script by hand before the first delivery (or to replace a `host_differs` edit), run from a clean checkout of the merged commit as root:

```sh
install -d -m 0755 /usr/local/lib/agent-platform
install -m 0755 scripts/backup-store.sh /usr/local/lib/agent-platform/backup-store.sh
```

The settings are the JSON file `/etc/agent-platform/backup.json` (another path: the variable `AP_BACKUP_CONFIG`). A missing default file means the defaults and no remote; a missing non-default `AP_BACKUP_CONFIG` or an invalid file ends the run with exit 2 before anything is done. Members, all optional:

| Member | Meaning | Default |
| --- | --- | --- |
| `store` | the store's path (an absolute path) | `/var/lib/ontology-platform/ont/v2` |
| `state` | a directory (absolute) for the lock and `last.json` | `/var/lib/agent-platform/backup` |
| `remote` | an `rclone` path `name:dir/sub` (letters, digits, `_`, `.`, `-`, `/`; no `..`); absent or `""` means no remote. The `rclone` configuration of root names `name` | none |
| `keep` | legacy member, accepted and ignored (nothing is deleted in the remote) | ignored |
| `keep_daily` | legacy member, accepted and ignored (nothing is deleted in the remote) | ignored |
| `archive` | read by `scripts/restore-drill.sh` only: the directory of the store's archive (absolute), whose one row the drill reads back (section "Monthly restore drill"); `""` means none | `/var/lib/agent-platform/store-archive` when `store` is the default, else none |
| `recipient` | an absolute path (no control character) of a file that holds exactly one OpenPGP public key, binary or armored, as `gpg --recipient-file` takes it; needed for a remote, and a value that is not such a path is refused (exit 2) | none |

The root of `gdrive-lifecycle` is the folder `00-system` by its `root_folder_id`, a setting of the host's rclone configuration that no file of the repository holds; a rebuilt host makes it again before the first backup, else the backup and archive folders are written at the Drive root (design 10.7).

Each run writes `<state>/last.json` (`at`, `store`, `backup`, `sha256`, `bytes`, `retention_failure`, `remote`, `remote_name`, `recipient_sha256`, `deleted` — always `[]`, `code`, and on `copyto`/`lsf` failure `remote_detail` `{"step","exit","class"}`) by a rename and prints one line `backup: <code or ok> <backup path or ->`. `sha256` and `bytes` are those of the plain local backup; `recipient_sha256` is the SHA-256 of the recipient file, null when the run did not read it. The exit is 0 (backup made, remote `copied`, `unchanged` or `none`; also `backup: busy` when a run holds the lock), 3 (backup made, a remote step failed: `code` is `recipient_missing` (a remote and no `recipient`), `encrypt_failed` (the recipient file is absent, empty or not a regular file, `gpg` is not on the path or fails, or its output is absent, empty or an SQLite file), `remote_copy_failed`, `remote_list_failed` or `remote_verify_failed`; the local backup stays) or 4 (`backup_failed` or `tier1_verify_failed`: nothing is copied). A run with a remote makes one `gpg` public-key encryption in a GnuPG home of its own under the state directory, so the GnuPG home of root is neither read nor written; no passphrase and no private key is involved. A backup is not copied again (`remote: unchanged`) only when the previous record is `copied` or `unchanged` with the same `sha256` and the same `recipient_sha256` (unless `--verify-restore` is passed). The file on the remote is named `<domain>-<YYYYMMDDTHHMMSSZ>-<12 hex>.sqlite.gpg` (SQL-core SQLite), `pg-hot-<YYYYMMDDTHHMMSSZ>-<12 hex>.dump.gpg` (PostgreSQL `corpus` hot dump), `pg-<database>-<YYYYMMDDTHHMMSSZ>-<12 hex>.dump.gpg` (PostgreSQL private database dump), or legacy `<YYYYMMDDTHHMMSSZ>-<12 hex>.sqlite.gpg`. Nothing is deleted in the remote: `scripts/backup-store.sh` never calls `rclone deletefile`, and after copying it verifies by `rclone lsf --format hsp --hash MD5` that every uploaded name matches the local encrypted file's size and MD5. The output of `gpg`, like that of `rclone`, is discarded, so a journal line never holds credentials. The working files (the encrypted file and the `gpg` home, names that begin with `.`) are removed at the end of each run, and a run removes those a killed run left. Read the state:

```sh
systemctl list-timers ont-backup.timer
systemctl is-failed ont-backup.service       # failed: the last run exited 3 or 4
python3 -m json.tool /var/lib/agent-platform/backup/last.json
```

There is no automatic restore command; **authorized Lead restores only** (`content/runtime-references/ONTOLOGY-USE.md`). The decryption key lives in Google Secret Manager (`vps-store-backup-key-2026-12`, project `project-7a7ef156-6ea9-43dd-a46`, recipient `/etc/agent-platform/backup-recipient.asc`, fingerprint `D65227C97FD4CD808899A871F4D5746C67C55FDA`). The live `work` store runs on PostgreSQL 17, so the former `work.sqlite` manual restore commands no longer apply; use the hot restore procedure of `docs/runbooks/ap-pg.md` (section "Store consumers and cutover status"; its step 3 is the full disaster recovery). Key material stays inside an ephemeral `0700` directory under `/dev/shm` and is removed before restarting writers. What is not offered: the encryption keeps what the remote holds from being read, but the credential that writes the remote can also delete its files, so a root process of the host can delete the copies; a remote with a credential that writes without delete, or a retention rule of its own, is a choice the user makes separately.

Undo: disable the timer and wait until a run that is going on has ended; the unit files stay in place.

```sh
systemctl disable --now ont-backup.timer
systemctl is-active ont-backup.service       # until it answers inactive or failed, not activating
```

The script, `/etc/agent-platform/backup.json`, the public key file, the state directory and the files already on the remote stay; remove the last three by hand when no run will happen again.

### Academy store backup (`ont-backup-academy`) and stale `ont/v2` retirement

`ont-backup-academy.timer` and `ont-backup-academy.service` back up the isolated Academy store (`/var/lib/ontology-platform/academy`: its SQLite files, or, once it is moved, `ap-pg dump-private`) hourly (`TimeoutStartSec=1800`) using `/usr/local/lib/agent-platform/backup-store.sh` with `AP_BACKUP_CONFIG=/etc/agent-platform/backup-academy.json` (sourced from `host/etc/agent-platform/backup-academy.json`, public key path only, no secrets; `ont-backup-academy.service` is guarded by `ConditionPathExists=/etc/agent-platform/backup-academy.json` and `backup-store.sh` refuses any missing non-default `AP_BACKUP_CONFIG` with exit 2 so it never falls back to `ont/v2`). For `academy*` SQLite backups, `ont backup` (local retention) gates pruning on real OS `SystemTime::now() >= 1797836220` (`2026-12-21T06:57:00Z`), `backup-store.sh` never deletes remote files, verifies Tier-1 integrity (`ONT_ROLE=academy ont --sql-store <dir> describe == ok`), and closes the same-digest skip whenever `--verify-restore` is passed. Stale `academy_{memory,read}.sqlite*` retirement under `/var/lib/ontology-platform/ont/v2` runs post-gate through `ont backup retire-stale-v2 --v2-dir /var/lib/ontology-platform/ont/v2 --academy-dir /var/lib/ontology-platform/academy --shim /usr/local/bin/edu-academy-memory --tier2-dir <DIR>`.

## Monthly restore drill

`scripts/restore-drill.sh` exercises the remote restore path once a month without touching the live store: it reads `remote` and `store` from `/etc/agent-platform/backup.json` (`AP_BACKUP_CONFIG`) and `<store>/backend.json`, sweeps any stale `ap-restore-drill.*` directories under `AP_DRILL_SHM_BASE` (default `/dev/shm`) left by a prior killed run (and, on PostgreSQL, the stale scratch databases of this very drill: `rehearse_drill_<stamp>` for `corpus`, `rehearse_drill_<database>_<stamp>` for another database), selects the newest encrypted backup (`pg-hot-*.dump.gpg` for a marker on the database `corpus`, `pg-<database>-*.dump.gpg` for one on another database, or `<AP_DRILL_DOMAIN>-*.sqlite.gpg`, by default `work-*`, for SQLite stores), fails `remote_backup_old` when the stamp in its filename is older than 26 hours (`remote_backup_future` when more than 1 hour in the future, or `remote_stamp_invalid` when it cannot be parsed, skipping download/decrypt/restore), downloads it into an ephemeral `0700` directory under that base, imports the decryption key from Google Secret Manager (`vps-store-backup-key-2026-12`, project `project-7a7ef156-6ea9-43dd-a46`) into a `0700` `GNUPGHOME` inside that directory, decrypts, and verifies the 12-hex SHA-256 prefix against the remote filename. `ap-restore-drill-academy.service` runs it for the Academy (`AP_BACKUP_CONFIG=/etc/agent-platform/backup-academy.json`, `AP_DRILL_DOMAIN=academy_memory`), whose drill is recorded in the store of the work (`AP_DRILL_RECORD_STORE`). On PostgreSQL, both `corpus` (`hot`) and private (`academy`) dumps follow the same path: the drill validates `<database>.counts.json` inside the decrypted tar (missing: `dump_counts_missing`; invalid or empty: `dump_counts_invalid`, before creating any scratch database), restores the tar through `ap-pg restore` (`pg_restore --exit-on-error --single-transaction`, no `--no-owner`/`--no-privileges`) into a scratch database (owned by `ont_engine` for `corpus`, or by `postgres` and closed to `ont_engine` for a private database), reads row counts of `heads`, `history`, and `action_log` for each declared schema and every table (`relkind` `r` or `p`, not temporary) outside `pg_catalog`, `information_schema`, `pg_toast` (and `public` for `hot`), compares the table counts both ways with `<database>.counts.json` using quoted `"<schema>"."<table>"` keys (failing `restored_counts_differ` with up to ten `count_differences` entries and `count_differences_total`), fills `local_counts` from the dump's member for `heads`, `history`, and `action_log` per schema, compares the digest with the local plain dumps of the same kind (for `corpus` `ap-pg-hot-*.dump` under `${AP_PG_DIR:-/var/lib/agent-platform/pg}/dumps/`, for the Academy `ap-pg-academy-*.dump` under `${AP_PG_DIR:-/var/lib/agent-platform/pg}/dumps-academy/`), and drops the scratch database. On SQLite, it runs `PRAGMA integrity_check` and row counts of `heads`, `history` and `action_log` read-only, compares the digest and counts with the newest local plain backup under `<store>/backup/` when one exists, and reads one archived row back from the newest segment when the store's archive directory (the member `archive`, section "The store's archive") holds one, decompressing that segment whole and failing the drill (`archive_read_failed`) when it cannot. It then kills `gpg-agent` and removes the ephemeral directory (on normal exit and signals; even after `SIGKILL` or OOM via `ExecStopPost` on `/dev/shm/ap-restore-drill.*`, and for the Academy because its `/dev/shm` ends with the unit's processes), and records one `eval_run` (`suite: backup-restore-drill`, `effort: deterministic`) through `ont action apply` under `ONT_ROLE=measure` (`record_eval_run`). On any drill or recording failure it exits non-zero so `ap watch`'s `services` detector opens `failed ap-restore-drill.service` or `failed ap-restore-drill-academy.service` (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`). `ap-restore-drill.timer` runs on the first of each month at `20:00:00 UTC`, `ap-restore-drill-academy.timer` at `21:00:00 UTC` (each `Persistent=true`, `RandomizedDelaySec=10m`: 05:00–05:10 and 06:00–06:10 KST, outside 04–13 UTC); `ap deliver` installs and enables them (`specs/ap/deliver.md` R48 to R50).

```sh
systemctl is-enabled ap-restore-drill.timer ap-restore-drill-academy.timer
systemctl is-failed ap-restore-drill.service ap-restore-drill-academy.service
printf '{"view":"eval_runs","args":{}}' | ont render
```

Undo: `systemctl disable --now ap-restore-drill.timer ap-restore-drill-academy.timer`; the unit files stay.

### Dump and drill schedule (UTC)

| Unit | Schedule | Limit |
| --- | --- | --- |
| `ap-pg-dump.timer` | daily `17:10:15 UTC` (full `ap-pg dump`, including `public`) | `TimeoutStartSec=3600` |
| `ap-pg-dump-hot.timer` | every 15 min `*:03,18,33,48:15 UTC` (`ap-pg dump-hot`, `-N public`) | `TimeoutStartSec=900` |
| `ont-backup.timer` | `hourly` (`backup-store.sh`: `dump-hot` at `:00`, encrypt, upload) | `TimeoutStartSec=1800` |
| `ont-backup-academy.timer` | `hourly` (`backup-store.sh`: `dump-private` or `ont backup`, encrypt, upload) | `TimeoutStartSec=1800` |
| `ap-restore-drill.timer` | day 1 `20:00:00 UTC`, `RandomizedDelaySec=10m` | `TimeoutStartSec=900` |
| `ap-restore-drill-academy.timer` | day 1 `21:00:00 UTC`, `RandomizedDelaySec=10m` | `TimeoutStartSec=900` |

### Recovery on a new server

Use `docs/runbooks/recover-host.md` (bare machine only; includes the list of what no copy holds, the status of the proof, and step timings). For restoring into a host that still has its store, use `docs/runbooks/ap-pg.md` ("Restore a dump").

## Restore from the live copy

The encrypted archives live in `vps-live-copy-enc` on the configured `rclone` remote as `live-copy-<UTC stamp>-<12 hex SHA-256 prefix>.tar.gz.gpg`. The decryption key is the same one described in section "The store's backup".

Keep only the key and `GNUPGHOME` in `/dev/shm`. Decrypt and unpack in an ephemeral `0700` directory on disk, not `/dev/shm`, because the archive is about 650 MB unpacked with the hard links on a host with little memory:

```sh
umask 077
keytmp=$(mktemp -d /dev/shm/live-copy-key.XXXXXX)
mkdir -m 0700 "$keytmp/gnupg"
stage=$(mktemp -d /var/tmp/live-copy-restore.XXXXXX)
# load the key into "$keytmp/gnupg" (see section "The store's backup")
gpg --homedir "$keytmp/gnupg" --batch --no-tty --quiet --decrypt --output "$stage/live-copy.tar.gz" -- "$enc_file"
sha256sum "$stage/live-copy.tar.gz"   # first 12 hex digits must match the filename
tar -xOzf "$stage/live-copy.tar.gz" RESTORE.txt
```

Follow `RESTORE.txt` (the first member of every archive) for what the archive holds and omits and for all restore steps and commands. `host-state/` holds the host's non-secret settings (the `/etc/agent-platform` list, `/etc/host-firewall.d/`, both stores' `backend.json`, `held-paths.json`, platform unit drop-ins under `/etc/systemd/system/{ap,ont}-*.service.d/*.conf`, `/etc/gitconfig`, and `rclone.txt` with only remote name, `type`, and `root_folder_id`), skipping symlinks, non-regular files, files over 64 KiB, unreadable entries, pupil-term matches (masking matching names as `(name-left-out)`), and anything matching the short secret-prefix check or credential filename filter; omitted paths and their reasons stand in `host-state/ABSENT.txt`. To restore an `ap-archive` backup using the copied state, copy `archive-state/` to a mode-0700 directory, name it in `AP_ARCHIVE_STATE`, and run `ap-archive restore <id> --into <empty directory> --key-file <path>`. A run with unreadable files, directories or repositories still uploads a copy, prints `live-copy: partial ... unread=<n>`, and exits 4 so the unit fails and `ap watch` alerts. When done, run `gpgconf --homedir "$keytmp/gnupg" --kill gpg-agent` and remove both `$keytmp` and `$stage`.

## PostgreSQL (ap-pg)

`ap-pg.service` runs the host's PostgreSQL 17 with pgvector in one container `ap-pg` (runbook `docs/runbooks/ap-pg.md`): port 5432 on `127.0.0.1` only, 1.5 GiB memory (`--memory 1536m --memory-swap 1536m`), `--oom-score-adj -500`, one CPU, `shared_buffers=384MB`, `maintenance_work_mem=256MB`, data in `/var/lib/agent-platform/pg/data`. `scripts/ap-pg prepare` makes `/var/lib/agent-platform/pg` (0700) and, once, `secrets.json` (0600, root), the only file holding the passwords of `postgres`, `corpus_writer` and `corpus_reader`; `scripts/ap-pg roles` applies them as SCRAM verifiers on psql's stdin, creates the database `corpus` and extension `vector`, and grants `corpus_reader` read on `public`'s tables now and later. `roles` also creates `ont_engine` (`LOGIN`, no password, `NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS`, `CONNECT` and `CREATE` on `corpus`) and `kcpalantir_ro` (`LOGIN`, no password, `NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS`, with grants coming only from the dump and `deploy/kcpalantir-feed.sql`), writes the data directory's `pg_hba.conf` (7 rules) and `pg_ident.conf` (three mappings) as the runbook's section "The engine's socket" lists them (each 0600, by rename; the first `pg_hba.conf` it replaces stays as `pg_hba.conf.before-<UTC stamp>`), reloads, and fails `hba_unreadable` unless `pg_hba_file_rules` reads back those rules and mappings with no error and no `trust` row. The engine reaches the server on the socket `/run/ap-pg/socket/.s.PGSQL.5432` (`prepare` makes `/run/ap-pg/socket` 0700, mounted as the container's `/var/run/postgresql`) as `ont_engine` by peer, mapped from the host's `root`; TCP stays `127.0.0.1:5432` with SCRAM-SHA-256. Its first user is lifecycle-corpus's `tools/release_pg.py --container ap-pg` (import and reconcile of the served release as the container's `postgres`). `ap-pg-dump.timer` starts `ap-pg-dump.service` daily at `17:10:15 UTC` (`Persistent=true`). `ap deliver` installs all three and enables `ap-pg.service` and the timer (`specs/ap/deliver.md` R48 to R50); its health gate runs `scripts/ap-pg probe` (`crates/ap/src/deliver_apollo.rs`), which also reports container cgroup v2 `memory` (`current_bytes`, `anon_bytes`, `file_bytes`, `shmem_bytes`, `limit_bytes`, or `null` when absent) and `socket` (true when `SELECT 1` answers as `ont_engine` through the socket; not part of `ok`). It holds the stores `work` and `corpus` in the database `corpus`, and, once `scripts/ap-academy-move install` has run, the Academy's personal data in the database `academy`, with a role, doors and dumps of its own (runbook section "The database of personal data").

```sh
systemctl is-active ap-pg.service
python3 -I -B scripts/ap-pg probe          # {"ok":true,"version":"17.12","vector":"…","listen":["127.0.0.1:5432"],"memory":{…},"socket":true}
ss -ltn | grep ':5432 '                    # 127.0.0.1:5432 alone
```

Undo: `scripts/ap-pg undo` stops and disables all 5 units (`ap-pg.service`, `ap-pg-dump.service`, `ap-pg-dump.timer`, `ap-pg-dump-hot.service`, `ap-pg-dump-hot.timer`) and removes the container; `/var/lib/agent-platform/pg` (data, dumps, secrets) stays unless `--remove-data --confirm`. The unit files stay; the next delivery finds them `same` and enables nothing. Undo of the socket's login alone, with the server running: copy the kept `pg_hba.conf.before-<stamp>` over `pg_hba.conf` and run `SELECT pg_reload_conf()` (`docker exec --user postgres ap-pg psql -U postgres -c 'SELECT pg_reload_conf()'`); it holds until the next start of `ap-pg.service`, whose `roles` writes the lines again unless this change's `scripts/ap-pg` is reverted first (runbook section "The engine's socket").

## The Academy store's rehearsal

`scripts/ap-academy-rehearse [--backup <file>] [--runs 5] [--bin <dir>]` (tests `ci/test_ap_academy_rehearse.py` and, on a
real server, `ci/test_private_database.py`) rehearses the move of `academy_memory` to the database `academy` on a copy of
the newest backup and on a throwaway server of its own, since no `rehearse_*` database of `ap-pg` may hold that domain
(`engine/specs/ont/store-pg.md` R49). It compares both sides and every function, exports back, compares again and leaves
nothing. The move itself, there and back, is `scripts/ap-academy-move` (tests `ci/test_ap_academy_move.py`;
`docs/runbooks/ap-pg.md`, "Move the Academy's store"). With the marker written,
`ont-backup-academy.service` copies `ap-pg dump-private` under the names `pg-academy-<stamp>-<12 hex>.dump.gpg`.

## Daily disk series

`scripts/ap-disk-series` records a daily disk usage time series so growth rates are directly observable across `/` and the twelve default roots (`/root/workspace`, `/root/.claude`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`, `/tmp`, `/root/.cache`, `/root/.local`, `/root/.agy-accounts`, `/root/.bun`, `/opt`, `/var/log`, `/var/cache`; none lies inside another, and all lie on the file system of `/`). Each run measures `/` (`size_bytes`, `used_bytes`, `free_bytes` via `df -B1`) and each existing root plus its immediate subdirectories using `du -x -B1 --max-depth=1` bounded with `nice -n 19`, `ionice -c 3` and `timeout`, appending one compact JSON line (`at`, `fs`, `top_dirs` holding the five largest immediate subdirectories across the roots, `roots` holding each root's `status`, `bytes`, and per-root `top_dirs` of its five largest immediate subdirectories, `measurement_failed`) to `/var/lib/agent-platform/measure/disk.jsonl`. The `du` of one root is bound by the smaller of `--timeout` (default 900 seconds) and what is left of `--total-timeout` (default 3000 seconds, whole seconds, rounded down); when less than one second is left, each existing root not yet measured records `status: "timeout"` without a `du`, the line is still written, and the exit is 1, so the roots never take longer than the total and the line is written before the unit's `TimeoutStartSec`. Absent roots record `status: "absent"`, total 0 and empty `top_dirs` without failing, even after the total ran out; a `df` failure or a `du` timeout/error records the cause in `measurement_failed` and exits 1 so `ap watch`'s `services` detector reports `failed ap-disk-series.service` (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`). `ap-disk-series.timer` starts `ap-disk-series.service` daily at `15:05:10 UTC` (`Persistent=true`); `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50).

```sh
systemctl is-enabled ap-disk-series.timer
tail -n 1 /var/lib/agent-platform/measure/disk.jsonl | python3 -m json.tool
```

Undo: `systemctl disable --now ap-disk-series.timer`; the unit files and `/var/lib/agent-platform/measure/disk.jsonl` stay.

## Minute load series

`scripts/ap-load-series` (`specs/ap/measure.md` R28, test `ci/test_load_series.py`) records this host's one-minute load and `agents.slice` memory once a minute, so that a criterion on the host's load or slice memory is read from a record and not from one look at `uptime`. Each run appends one compact JSON line of five members `{"at", "load1", "cpus", "agents_slice", "tailnet"}` to `/var/lib/agent-platform/measure/load.jsonl`: `at` the UTC time to the second, `load1` the one-minute load average (`/proc/loadavg`, two decimals), `cpus` the host's CPU count, and `agents_slice` (`{"current_bytes", "anon_bytes", "file_bytes", "high_events", and optional "kernel_bytes"}` read from `--slice-cgroup`, default `/sys/fs/cgroup/agents.slice`, via `memory.current`, `memory.stat` (`anon`, `file`, optional `kernel`) and `memory.events` (`high`), or `null` when that directory does not exist), and `tailnet` the established TCP sockets on this host's tailnet address by peer and port (`opened_by`, `bytes_in`, `bytes_out`, `sockets`, `new`), or `null` when a command fails. It uses the Python standard library only and calls two commands, `tailscale status --json` (peer host names) and `ss` (`ss -tlnH`, `ss -tinH`); it reads nothing else but the load, the CPU count and the optional slice cgroup files, and writes two files: `load.jsonl`, created owner-only (`0600`) when absent, each line appended under the file's lock, and the owner-only state file `.load.jsonl.tailnet-state.json` beside it, the sockets of the previous minute that `new` counts against. The series is read by a Lead (`ap watch`'s R53 is retired). Retention: when the oldest line is more than 31 days old, the run writes the lines of the last 30 days to a new owner-only file beside it and renames that over the old one, so the file is rewritten at most once a day and holds 30 to 31 days (about 45,000 lines, under 6 MB). An output that cannot be written, an existing `--slice-cgroup` directory whose required files or keys cannot be read or parsed, or a rewrite that fails, is one line `error: ...` on standard error and exit 1, which `ap watch`'s `services` detector reports as `failed ap-load-series.service`. `ap-load-series.timer` starts `ap-load-series.service` at second 0 of every minute, in `agents.slice` with `Nice=19`; it has no `Persistent=`, since a missed minute has no load to record later. `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50); there is no hand step.

```sh
systemctl list-timers ap-load-series.timer
tail -n 3 /var/lib/agent-platform/measure/load.jsonl
# the share of the last hour's minutes with load1 at or under 1.8
python3 -I -c 'import json,sys,datetime as d; c=(d.datetime.now(d.timezone.utc)-d.timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ"); r=[json.loads(l) for l in open(sys.argv[1]) if l.startswith("{")]; r=[x for x in r if x["at"]>=c]; print(len(r), sum(x["load1"]<=1.8 for x in r)/len(r) if r else None)' /var/lib/agent-platform/measure/load.jsonl
```

Undo: `systemctl disable --now ap-load-series.timer`; the unit files and `/var/lib/agent-platform/measure/load.jsonl` stay.

## Windows free memory reading

`scripts/ap-pc-memory` (`specs/ap/check.md` R4, R16, test `ci/test_pc_memory.py`) reads Windows' free physical memory from the PC every two minutes when `hosts.pc.windows` (`{target, min_free_mb}`) is configured in `/etc/agent-platform/policy.json`, so `ap check` and `ap run` (for authors) enforce a separate Windows memory floor before placing work on the PC. When the policy file or member is absent, it exits 0 without opening the target file, calling `ssh`, or writing a file. Otherwise it opens the local file named by `hosts.pc.windows.target` (in no repository, one JSON object with exactly `ssh` and `identity`) without following a link at the last component of the path (the directory is root's), refuses it unless it is a regular file owned by the user running the reader with no group or other permission bits and at most 4 KiB (`target_missing`, `target_unsafe`, `target_invalid`, exit 1, writing `null` and never printing `ssh` or `identity`), then runs `ssh` with `BatchMode=yes`, `StrictHostKeyChecking=yes`, `ConnectTimeout=12`, at most 40 seconds in all, and `/mnt/c/Windows/System32/typeperf.exe "\Memory\Available MBytes" -sc 1`, and atomically writes `/var/lib/agent-platform/pc-memory/windows.json` (`{"at": <UTC RFC 3339>, "free_mb": <int or null>}`, mode `0644`). Unreachable (`ssh` exit 255 with connection refused, connection or operation timed out, no route to host, connection closed or reset, or could not resolve hostname; or 40s timeout) writes `null` and exits 0; any other failure writes `null`, prints one kind line on stderr without raw output text, and exits 1 so `ap watch` sees `failed ap-pc-memory.service`. `ap-pc-memory.service` runs under `ProtectSystem=strict`, `ProtectHome=read-only`, `StateDirectory=agent-platform/pc-memory`, and `ReadWritePaths=/var/lib/agent-platform/pc-memory`.

Undo: `systemctl disable --now ap-pc-memory.timer`; the unit files and `/var/lib/agent-platform/pc-memory/windows.json` stay.

## Observatory record

Undo: `systemctl disable --now ap-observatory-record.timer`; the unit files and `/var/lib/agent-platform/observatory` stay, and `ap watch` reports the timer as late until it runs again or its row is taken out.

## Observatory page

`ap-observatory-page.service` runs `/usr/local/bin/ap-observatory-page serve` (`specs/ap/observatory-page.md`) behind `tailscale serve` with `Environment=ONT_ROLE=none` and a restricted `/run` (`TemporaryFileSystem=/run:ro`, `BindPaths=/run/observatory-page`, `BindReadOnlyPaths=/run/systemd`). Because `ProtectHome=yes` hides `/root`, `ap deliver` installs `scripts/ap-observatory-page` to `/usr/local/bin/ap-observatory-page` (mode `0755`, under `AP_INSTALL_DIR`) alongside the unit file (`specs/ap/deliver.md` R92), writing `<state>/observatory-page.restart-pending` before replacing the binary and running `systemctl try-restart ap-observatory-page.service` when the unit file exists. `words put` reads the rosters by the rules of `ap-pupil-terms` beside it, so it is run as `scripts/ap-observatory-page words put` from the checkout of this repository; the installed copy has no such neighbour and answers `roster_unreadable`. The release directory (`/opt/observatory/current`), allow file (`/etc/agent-platform/observatory-allow.json`, mode `0600`, exact form `{"logins": ["<login>"], "refuse_from": ["<address>", ...]}`, both non-empty and no other member; `refuse_from` holds the addresses that `tailscale ip` prints on this host), words directory (`/var/lib/agent-platform/observatory-words`, mode `0700`), and `tailscale serve` entry stay by hand. Once those files are in place on a brand-new host, run `systemctl start ap-observatory-page.service` by hand: `try-restart` does not start an inactive unit, and a start that a `ConditionPathExists=` condition skipped is not tried again before the next boot.

Undo: `systemctl disable --now ap-observatory-page.service`; the unit file and `/var/lib/agent-platform/observatory-page` stay.

## The archive of session records

`scripts/ap-archive` (contract `specs/ap/archive.md`, test `scripts/test-ap-archive.sh`) moves whole old session records (`session-records`, 7 days) and closed task directories (`task-dirs`, 7 days, R40) off this host as one encrypted archive on the remote. `deploy/ap-disk-series.service` carries a non-destructive `ExecStartPost=-` hook (`scripts/ap-disk-archive-hook`, under `Slice=night.slice`, `IOSchedulingClass=idle`, `Nice=19`) that runs `upload --verify` on any `uploaded` record, skips `plan` and `upload` for any class that already has an `uploaded`, `verified` or `restorable` record (avoiding duplicate daily uploads while local files await owner-word prune), runs ciphertext `upload` to `gdrive-lifecycle:` only when `/` free `< 30 GiB` or reclaimable bytes `>= 1 GiB`, sends `SIGTERM` before `SIGKILL` on timeout so `/dev/shm` GnuPG homes are cleaned, and continues to the next class; transient Drive/rclone failures are ignored by the `-` prefix so `ap-disk-series` never breaks, and the hook **never** calls `prune` or `close`. Verbs: `plan <class>`, `upload <class>`, `upload --verify <id>`, `check-restore <id> --key-file <path>`, `prove <id>`, `restore <id> --into <dir> --key-file <path>`, `prune <id> --owner-word <key> --client <name> --agent <name> --session <id>`, `prune <id> --policy <key> --client <name> --agent <name> --session <id> [--dry-run]` and `close <id> --client <name> --agent <name> --session <id>`. Only `prune` deletes, and only local files; nothing of this tool deletes on the remote. `--policy` applies solely to `agy-sessions` under an active `enforce` `v3_host_restore` `standing_prune_policy` (`specs/ap/archive.md` R64); `--dry-run` writes nothing. The roots for `session-records` are `/root/.claude` and each `/root/.claude/homes/<home>`, or `AP_ARCHIVE_ROOTS` (joined by `:`). The root for `task-dirs` is `/root/workspace/work`, or `AP_ARCHIVE_WORK`.

- Settings: `recipient` and the name of `remote` (the text before its first colon) of `/etc/agent-platform/backup.json` (`AP_BACKUP_CONFIG`), the same public key as the store's backup; the archives go to `<remote name>:vps-session-records-enc/<id>.tar.zst.gpg` (`session-records`) and `<remote name>:vps-task-dirs-enc/<id>.tar.zst.gpg` (`task-dirs`). A remote directory that does not exist yet lists as empty (rclone's exit 3), and the first `rclone rcat` makes it.
- State: `/var/lib/agent-platform/archive` (`AP_ARCHIVE_STATE`, mode 0700, owned by `root`) holds `lock` (exact preserved filename), `log.jsonl` (one line a change of state; the last line of an id is its record), `<id>.manifest.gz`, `<id>.started.jsonl` (mode 0600, written before a session's first unlink and removed when the record is closed), plus `scripts/ap-disk-archive-hook`'s `hook.lock` (mode 0600, cycle-wide non-blocking serialization) and `hook-last.json` (mode 0644, metadata-only schema v1). `held-paths.json` (regular file, owned by the running user, mode not writable by group or others, at most 64 KiB) holds the directories that may not be sent or pruned until decided, in the exact form `{"schema_version": 1, "held": []}` (up to 200 normalized absolute paths, each at least two components deep). It is created by hand on a new host and no real path lives in the repository; without a valid file, `plan`, `upload` and `prune` refuse `held_paths_unreadable` (exit 2) before anything is read or sent (`upload --verify` does not read it). The GnuPG home of a run is a 0700 directory under `/dev/shm`, removed when the run ends. Wave 14 extends `ontology/work.schema.json` additively to `work@58` (`11` `archive_class_kind` values: 2 prunable + 8 upload-only including `ont-v2-frozen` and `pg-hot-dumps-old` + `rebuildable`). Both new classes are strictly `upload_only: True` (`0 B` autonomous local deletion). `ap deliver` installs `work@58` schema (`crates/ap/src/deliver.rs:5673`) strictly before deploying scripts (`5712`). **Rollback rule:** NEVER `git revert` `ontology/work.schema.json` back to `57` (`crates/ap/src/deliver.rs:1257-1262` refuses lower schema versions with `schema_differs`); rollback MUST be a forward scripts-only revert keeping schema `work@58` (all 9 original enum values remain valid).
- Lock hierarchy & `ap-pg` coordination: `hook.lock` (hook only) is outside `ap-archive`/`ap-pg`. Inside `ap-archive`, `AP_ARCHIVE_STATE/lock` (Level 1) is always acquired before `.dump-daily.lock` or `.dump-hot.lock` (Level 2). `ap-pg dump` holds `.dump-daily.lock`; `ap-pg dump-hot` holds `.dump-hot.lock` (separate locks so daily dumps never block 15-minute hot dumps). `ap-archive upload pg-dumps-old` opens selected dump FDs under `.dump-daily.lock` (`PG_DUMP_LOCK_MAX_HOLD_SECONDS=240s`); `ap-archive upload pg-hot-dumps-old` probes `.dump-hot.lock` read-only in `plan` (never `O_CREAT`) and opens selected dump FDs under `.dump-hot.lock` (`PG_HOT_DUMP_LOCK_MAX_HOLD_SECONDS=5.0s`), releasing the lock before network streaming. Pre-existing `ap-pg` retention constants (`KEEP=3`, `KEEP_RECENT=8`, `KEEP_HOURLY=24`, `KEEP_DAILY=3`) remain unchanged.
- `plan` reads the roots and `held-paths.json` (and the store for `task-dirs`) and prints `class`, `cutoff`, `sessions`, `files`, `bytes`, `links_skipped` (plus `unresolved_holds` for `task-dirs`, and `kept_held` when >0). `upload` lists the remote, marks `abandoned` a record an earlier run left `uploading`, reads every selected file once into the manifest, streams `tar | zstd | gpg --encrypt | rclone rcat` (nothing staged on the host; `ExactHashingReader` enforces exact byte/SHA-256 parity and post-stream identity verification before writing `stable_stream: true` strictly to `log.jsonl`) and ends `verified` when the listing holds exactly one object of the name with the MD5 and byte count it sent. `upload --reconcile-only <class>` runs deterministic R11 reconciliation (`uploading -> abandoned`, never deleting remote objects) under `AP_ARCHIVE_STATE/lock`. `store_record_failed` surfaces store recording failures explicitly. `check-restore` reads the object back through `gpg --decrypt` with the key file given and ends `restorable` when every member's name, size and SHA-256 equals the manifest.
- `restore` reads the object of a record (`verified` or later) back into an existing empty directory, every file at its path with its SHA-256 compared, and changes no state; a member with an absolute path, a `..` component, a link or a special file is `member_unsafe`.
- `prune` takes a `restorable` record and the owner's word (`ont search` then `ont get` of `owner_word`: granted, act class `deletion`, target exactly `ap-archive:<class>:<id>`), validates the word's use once in the store, then deletes the manifest's files, a session or task directory whole or not at all: a group any file of which changed in size or mtime or is held open by a process (`/proc/*/fd`) keeps every file (`kept_changed`, `kept_open`, `kept_with_session`), and each file is tested again directly before its delete; the N/G/P keep rules (protected names/private root, any repository in a task dir or session dir, session `.jsonl` `cwd` values clear of N and P) count kept rows in `kept_protected`. A `cwd` directory that is gone, or an own `.jsonl` without a `cwd`, keeps the session; so prune sessions before the worktrees and task directories they worked in are removed. It writes `pruned` with the counts and `bytes_freed`, applies `use_owner_word` once (claim `role` `lead`, the `--agent` and `--session` given, request id `<id>-use-word`, without `ONT_ROLE`) and ends `closed`. A prune cut after `pruned` is finished by `close` with the same `--client` and `--agent`.
- Exits: 0 done; 2 refused before any effect (`usage`, `unknown_class`, `busy`, `recipient_missing`, `remote_missing`, `unknown_record`, `record_not_uploaded`, `record_not_verified`, `into_not_empty`, `record_not_restorable`, `work_root_differs`, `holds_unresolved`, `store_unqualified`, `proc_unreadable`, `word_missing`, `word_not_granted`, `word_other_act`, `word_other_target`, a code the store answers such as `not_granted`, `store_unreadable`, `record_not_pruned`, `close_other_actor`, `state_write_failed`); 3 a step failed after an effect (`remote_failed`, `stream_failed`, `readback_mismatch`, `restore_mismatch`, `member_unsafe`, `delete_failed`, `state_write_failed` — inspect and remove any link or directory at `<id>.started.jsonl` by hand — `word_use_refused`, or a mid-prune guard failure after unlink/rmdir). The error is one line `{"error":{"code":"<code>"}}` on standard error.

The first use (a trial root first, then the class's default roots); `prove` fetches a pinned numeric decryption key version from Google Secret Manager into a 0700 directory under `/dev/shm` and removes it on every exit, failure or signal:

```sh
python3 -I scripts/ap-archive plan session-records
AP_ARCHIVE_ROOTS=<trial root> python3 -I scripts/ap-archive upload session-records   # ends "state":"verified"
python3 -I scripts/ap-archive prove <id>                                             # ends "state":"restorable"
tail -n 1 /var/lib/agent-platform/archive/log.jsonl | python3 -m json.tool
```

A record left `uploaded` (a listing that did not yet show the object) is verified again by `upload --verify <id>`. Undo: none is needed for these steps; they delete nothing, and an object on the remote stays until the Lead names it.

The prune of a `restorable` record, after the owner's word naming `ap-archive:session-records:<id>` (act class `deletion`) is granted in the store; the Lead reads the free space before and after:

```sh
df -B1 /
python3 -I scripts/ap-archive prune <id> --owner-word <word key> --client ap-archive --agent <agent> --session <session>   # ends "state":"closed"
df -B1 /
```

The line names `deleted`, `kept_changed`, `kept_open`, `kept_with_session`, `kept_protected`, `already_absent` and `bytes_freed`, and the owner word reads `used`. A run that ended `pruned` (exit 3 `word_use_refused`, or a cut run) is finished by `close <id>` with the same `--client` and `--agent`. Undo: the files come back by `restore <id> --into <empty dir> --key-file <path>` and a copy from there to their paths; the deletion itself is not undone.

## The store's archive

`/var/lib/agent-platform/store-archive` holds the rows that left `work.sqlite` while the work store was SQLite, as segments `<domain>-archive-<YYYYMMDDTHHMMSSZ>.{history,action_log,action_edits,fn_calls}.jsonl.gz`, each with a `.sha256` and a `.manifest.json`, and encrypted copies lie under `<remote>/store-archive/`. No program writes a segment now; the files and the copies stay. A row is one JSON line, keyed by `seq` (`fn_calls`, `action_log`), `sequence` (`history`) or `action_seq` and `ordinal` (`action_edits`):

```sh
zcat /var/lib/agent-platform/store-archive/*.fn_calls.jsonl.gz | python3 -c 'import json, sys; [print(l, end="") for l in sys.stdin if json.loads(l)["seq"] == int(sys.argv[1])]' <seq>
```

The monthly restore drill reads one archived row back (section "Monthly restore drill").

## Storage telemetry

`scripts/ap-storage-check` inspects the SQLite stores, `ont --sql-store <store> describe` byte size (`describe_bytes`), and the vector corpus read-only against ADR-001 Stage 3 thresholds; when `ont describe` fails (exits non-zero, times out, or cannot run), it records `status: "warn"` with `measurement_failed` naming `describe_bytes` and its `cause` (not a Stage 3 trigger). With `--record <path>` it appends one compact JSON line per run to the JSONL time series (created mode `0644`, never rewriting earlier lines); with `--fail-on-measurement-failure` (set on `ap-storage-check.service`) it exits 1 only when `measurement_failed` is non-empty so `ap watch`'s `services` detector reports `failed ap-storage-check.service`, while a Stage 3 trigger stays `status: "warn"` in stdout and the `--record` line and exits 0 under the unit (`--fail-on-warn` stays available for manual use). Reason: a met Stage 3 trigger opens a finding: `ap watch`'s `storage` detector reads the newest `--record` line and opens one finding per met trigger (`stage3 <metric> <target>`, severity `act`), sees it again while it stays met and closes it once a newer line no longer holds it (`specs/ap/watch.md` R52), while a broken measurement keeps a watch finding of its own (`failed ap-storage-check.service`), which a dismissed or long-standing capacity finding can never hide (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`, `watching-checks.md:41`). `ap-storage-check.timer` starts `ap-storage-check.service` daily at `17:40:10 UTC` (`Persistent=true`); `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50).

`scripts/ap-storage-check` also validates `backup.json` (`archive_hook_config`) and `AP_ARCHIVE_STATE/hook-last.json` (`archive_hook_status`) fail-closed via `O_RDONLY | O_NOFOLLOW` (max `65536` bytes): missing, symlinked, malformed, invalid, future-timestamped, or stale (`> 36h`) status appends `measurement_failed` (exit `1` -> `ap watch` `services` detector). `consecutive_degraded_cycles >= 2` or `remote_ok == false` emits `stage3_triggers` metric `archive_hook_degraded` (exit `0` -> `ap watch` `storage` detector). Live `/` free space `< 15 GiB` is evaluated independently of `hook-last.json` and emits `root_free_gib_critical` (`stage3_triggers`, exit `0` -> `ap watch` `storage` detector). `ap-storage-check.service` runs as `root` (verified able to read `0700` `/var/lib/agent-platform/archive` and `0644` `/etc/agent-platform/backup.json`).

```sh
systemctl is-enabled ap-storage-check.timer
tail -n 1 /var/lib/agent-platform/storage-check.jsonl | python3 -m json.tool
```

Undo: `systemctl disable --now ap-storage-check.timer`; the unit files and `/var/lib/agent-platform/storage-check.jsonl` stay.

## The CPU quota

The persistent CPU ceilings of `agents.slice` (`CPUQuota=25%`), `lanes.slice` (55 %), `user-0.slice` (80 %), `system.slice` (`CPUQuota=100%`) and `night.slice` (`CPUQuota=50%`, `CPUWeight=idle`, `MemoryHigh=2G`, `MemoryMax=3G`), their budget, their install and read-back and their undo are in `host/deployments/cpu-ceiling/README.md`. The turn of `ap quota`, with its `ap-quota.service` and `ap-quota.timer`, is retired: no running code sets a slice's quota at runtime, and the persistent `CPUQuota` of `agents.slice` and `system.slice` is those two drop-ins.

The policy file (`/etc/agent-platform/policy.json`, or the path in `AP_POLICY_FILE`) names the slice in its member `quota`. The member is validated by `ap policy check` (`specs/ap/policy.md` R12):

```json
{"quota": {"slice": "agents.slice", "busy_limit": 90, "margin": 5, "floor": 10, "ceiling": 25}}
```

Only `slice` is required. The values are per cent: `busy_limit` of all CPUs, `margin` of all CPUs kept under it, `ceiling` and `floor` of one CPU (the `ceiling` is the value the slice's persistent setting holds). `ap run` does not read the member.

Read the slices' ceilings:

```sh
systemctl show -p CPUQuotaPerSecUSec agents.slice lanes.slice user-0.slice system.slice     # 250ms is 25 %, 550ms is 55 %, 800ms is 80 %, 1s is 100 %
```

## The merge train

`ap merge run` (`specs/ap/merge.md`) without a flag is the dispatcher: one read of the open merges, then `systemctl start --no-block ap-merge@<key>.service` without waiting for each trunk that has one, exiting 0 or 12 (when a start failed or a trunk key holds a byte outside letters, digits, `_`, `.` and `-`); it then queues each accepted head that is ready and that nobody queued (R26: a draft pull request or an active hold keeps a head out). Each trunk runs in its own template instance `ap-merge@.service` (`Type=exec`, `ExecStart=/usr/local/bin/ap merge run --trunk %i`, `SuccessExitStatus=11 13`, `RestartForceExitStatus=13`, `RestartSec=1`, `StartLimitIntervalSec=0` in `[Unit]`, no `[Install]`, no `TimeoutStartSec`), one merge a process under its lock file (`/var/lib/agent-platform/merge.lock.<trunk key>`, without blocking), so nothing that happens on one trunk delays another. It builds deterministic candidates, waits for required checks (`merge.check_minutes`, default 90), lands without bypass or force push (on `park-kyungchan/lifecycle-platform` the rulesets of `main` list no bypass actor, as `github/apply --check` reads them; a landing that would need one stops, `specs/ap/merge.md` R14), reads the real branch back before closing, starts `ap-deliver.service` after a landing, and exits 0 (landed, idle or busy), 11 (tried, did not land; treated as success so only 12 fails the unit, read from `ap merge status` or `ap status --wait --pr`), 12 (error) or 13 (closed and another merge waits first in that trunk's queue, restarting the instance after 1 second). `ap merge request` and `ap merge approve` start `ap-merge@<key>.service` best-effort (`worker: "started"`, or `"not_started"` without calling `systemctl` if the key has another byte). `ap-merge.service` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `Environment=ONT_ROLE=train`, `Environment=HOME=/root`, `PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` so `git`, `gh` and `openssl` are on the path and `gh` reads `/root/.config/gh`, the R52 confinement lines, and no `TimeoutStartSec`) runs the dispatcher and holds no credential of its own: it uses the host's `gh` login and the Lead's App (`specs/ap/merge.md` R9); exit 12 fails the unit. `ap-merge.timer` (`OnBootSec=1min`, `OnUnitInactiveSec=1min`) runs the dispatcher every minute as the retry after an error; `ap deliver` installs the unit files and enables the timer (`specs/ap/deliver.md` R48 to R50). After a rollback to a commit without `ap-merge@.service`, its file may stay with the row `failed` (`specs/ap/deliver.md` R49 to R51); then stop the instances and remove the file by hand.

Declare each repository's trunk once with `declare_trunk` (read `ap merge status` or `ont search` for `object_type: "trunk"` first, since `declare_trunk` refuses `trunk_exists`): the key holds only letters, digits, `_`, `.` and `-` (for example `lifecycle-platform-main`), because it is the instance of the unit (`specs/ap/merge.md` R3).

```sh
printf '{"object_type":"trunk","limit":50}\n' | ont search
TIP=$(git ls-remote "https://github.com/<owner>/<name>.git" refs/heads/main | awk '{print $1}')
cat <<JSON | ont action apply --client ap-merge
{
  "action_type": "declare_trunk",
  "request_id": "declare-trunk-<name>-1",
  "agent": "lead",
  "session": "<session id>",
  "role": "lead",
  "parameters": {
    "trunk": {
      "object_type": "trunk",
      "namespace": {"instance": "vps://palantirkc", "account": "root"},
      "native_key": "<name>-main"
    },
    "repository": "<owner>/<name>",
    "branch": "main",
    "tip": "$TIP"
  }
}
JSON
```

Read the state:

```sh
systemctl list-timers ap-merge.timer
systemctl is-failed ap-merge.service 'ap-merge@*.service'
journalctl -u ap-merge.service -u 'ap-merge@*.service' -n 10 -o cat
ap merge status
printf '{"object_type":"merge","limit":20}\n' | ont search
```

Undo (how to stop the train): disabling the timer alone does NOT stop the train, because each `ap merge request` and `ap merge approve` starts `ap-merge@<key>.service` (`specs/ap/merge.md` R2, R13). Put an active hold on the trunk first with `set_hold` (an active hold refuses both `request_merge` and `start_merge` with `held`, so neither `ap merge request` nor a started worker lands anything), then disable the timer and stop the dispatcher and all instances. `specs/ap/merge.md` R11's restart read recovers a run stopped midway (rebuilding the candidate and reading the branch before closing `landed`, `base_moved`, or `failed`, or resuming at R7). Lifting the hold (`lift_hold`) requires the owner's word (`grant_owner_word` with `act_class: "hold_lift"`), so restarting a stopped train is not a Lead-only act.

```sh
cat <<'JSON' | ont action apply --client ap-merge
{
  "action_type": "set_hold",
  "request_id": "hold-trunk-<name>-1",
  "agent": "lead",
  "session": "<session id>",
  "role": "lead",
  "parameters": {
    "subject": {
      "object_type": "trunk",
      "namespace": {"instance": "vps://palantirkc", "account": "root"},
      "native_key": "<name>-main"
    },
    "effect": "merges on <name>-main",
    "until": "<condition to lift the hold>"
  }
}
JSON
systemctl disable --now ap-merge.timer
systemctl stop ap-merge.service 'ap-merge@*.service'
systemctl is-active ap-merge.service 'ap-merge@*.service'   # until none answers active or activating
```

## Routes

`ap route index` (`specs/ap/route.md`) writes one record per heading of each `*.md` file at `origin/main` of lifecycle-platform (the engine's `engine/` included; after `git fetch origin main` in the clone the policy's `repositories` names for it; no checkout is read or changed) and of the installed shared instructions under `/root/.agents`, and one per component of each repository's `map.json`, into `/var/lib/agent-platform/route`, which the store's sources `sections` and `components` read (schema version 14), and indexes the two sources. `ont fn route` answers from them. `ap-route.service` (`Type=oneshot`, run of `/usr/local/bin/ap route index --prune` with the repository and `--instructions /root/.agents`, in `agents.slice`, `Nice=10`) is one run; `ap-route.timer` starts it every ten minutes (`OnCalendar=*:0/10`, `Persistent=true`). With `--prune`, the files of a repository the service no longer names are removed and their sections retracted. A fetch that fails (also on Git's ref lock while `ap deliver` fetches the same clone) keeps that repository's previous file until the next run; the other way round, their fetch can fail on this run's lock for the seconds it holds it, and they recover on their next run. The Academy's repository is never named: the command refuses an `education-` or `academy-` name.

`ap deliver` installs `ap-route.service` and `ap-route.timer` and enables the timer (section "The unit files"); a run needs the engine and the schema of version 14, which delivery installs too. For a first run now, not at the next tenth minute, as root: `systemctl start ap-route.service`.

Read the state:

```sh
systemctl list-timers ap-route.timer
journalctl -u ap-route.service -n 1 -o cat            # one line per run: records, appended, renewed, retracted, kept, removed
printf '{"parameters":{"words":"how a schema version is installed"}}' | ont fn route
```

A run that exits 3 (an index that did not hold, a file it could not write) fails the service; the files and the store's objects stay as the last run that held left them, and the function answers `"stale": true` once they are older than an hour.

Undo: disable the timer and wait until a run that is going on has ended; the unit files stay in place. The sections stay in the store, stale after an hour; to retract them, remove the files of `/var/lib/agent-platform/route` and run `ont index --source sections --source components` once.

```sh
systemctl disable --now ap-route.timer
systemctl is-active ap-route.service                  # until it answers inactive or failed, not activating
```

## The watch

`ap watch` (`specs/ap/watch.md`) is one pass: under the lock `pass.lock` of `/var/lib/agent-platform/watch/` the detectors of `PASS_ORDER` (13, `delivery` through `holds`; `ci` and `sessions` are retired) read the host (`storage` the newest line of `/var/lib/agent-platform/storage-check.jsonl`, one finding per met Stage 3 trigger), and the pass opens, sees again, reopens and closes findings of the store whose detector is `watch:<name>`; it writes nothing else but its `state.json` and `alerts.json` (the open findings the owner is told of by LINE, `specs/ap/watch.md` R57), and it stops, starts, restarts and kills nothing:

- `delivery`: reads `/var/lib/agent-platform/deliver/last.json` for age, end state and checkout forwarding.
- `login`: compares the SSH and sudoers login path with `login.json` (the TOTP secret file by `stat` alone).
- `services`: lists failed systemd units and timers that have not fired within three intervals.
- `host`: checks disk free space and, when the policy names `hosts.pc`, more than two checks of the last 24 hours in `checks.jsonl` taken by no worker (`check fallback`, `specs/ap/watch.md` R58).
- `records`: checks `/var/lib/agent-platform/backup/last.json` and recent store actions for stale local or remote backups, and the second store's record beside it for its remote copy.
- `accounts`: checks Claude account `.credentials.json` expiry (only the expiry timestamp is kept) and the PC stage account's Claude sign-in expiry (`sign-in pc`, `specs/ap/watch.md` R59).
- `checks`: checks GitHub `main` workflow conclusions, open Dependabot alerts, settings drift from `settings.json` (written hourly by `ap watch --read-settings`), and stage-token expiry for policy repositories.
- `runtimes`: checks `--version` and `--help` flags of `claude` and `agy` against the flags `ap run` invokes.
- `drift`: compares by SHA-256, without fetching, four sources, the first three at the commit K the installed `ap` names, read from delivery's clone `/var/lib/agent-platform/deliver/lifecycle-platform` (`specs/ap/watch.md` R34): the files listed in `host/deployments/host-artifacts.json`; the unit files of `deploy/`, with `/etc/systemd/system/<name>`; the files of `host/etc/`, `host/etc/x` with the host's `/etc/x` (between the delivery that installs K and the Lead's change of the member `etc`, the operations repository's installer still writes the host's policy, from a source with the same bytes at the import; a merge there in that window is a `drift` finding until the change); and, when the policy names a valid `apcheck@<node>` in `hosts.pc.ssh` and the PC is reachable, the checks account's `ont` binary (read-only digest probe over `tailscale ssh`, `specs/ap/watch.md` R33) against the host's `/usr/local/bin/ont`.
- `credit`: when the policy has the member `api` (`specs/ap/api.md` R3), reads the runs of role `batch` of the store by the rule `ap api batch` counts with: the month's counted spend at 80 % of a stop (`stop standard`, `stop soak`), a batch run still running more than 26 hours after its start (`unsettled <run>`), and the key file's mode by `stat` alone, never its bytes (`key mode`, urgent, when it is not a regular file of mode 600); without the member it reads nothing and its findings are neither seen nor closed.

`ap-watch.service` (`Type=oneshot`, run of `/usr/local/bin/ap watch`, `Nice=10`, `TZ=UTC` so that `systemctl` prints the times the pass reads in UTC, a `PATH` with `/usr/sbin` for `sshd`, no `Restart=`) is one pass; `ap-watch.timer` starts one at every fifth minute (`OnCalendar=*:0/5`) and makes up no pass missed while the host was down. `ap-watch-settings.service` (`Type=oneshot`, run of `/usr/local/bin/ap watch --read-settings`, `Nice=10`, `CPUQuota=15%`, `TimeoutStartSec=600`, same `Environment=` and hardening lines, no `Restart=`) runs `github/apply --check` hourly under `settings.lock` (never `pass.lock`) and writes `/var/lib/agent-platform/watch/settings.json`; `ap-watch-settings.timer` starts it on `OnCalendar=hourly` (`AccuracySec=1s`, `Persistent=false`). `ap-quota-feed.service` (`Type=oneshot`, run of `/usr/local/bin/ap watch --feed-quota`, `Nice=10`, `CPUQuota=100%`, `TimeoutStartSec=240`, `TZ=UTC`, `HOME=/root`, `ONT_ROLE=watch`, a `PATH` holding the `agy` and `codex` binary directories and `/usr/local/bin`, same hardening lines, no `Restart=`) updates `quota-agy`, `quota-codex` and `quota-claude` `credit_pool` rows hourly under `quota.lock` (never `pass.lock` or `settings.lock`); `ap-quota-feed.timer` starts it at `:30` every hour (`OnCalendar=*:30:00`, `AccuracySec=1s`, `Persistent=false`). Each pass, settings read and quota feed is a new process of the installed `ap`: a delivery of `ap` reaches the next run with no restart. The answer of each pass is one line in the journal.

Because `gh` reads the root user's GitHub sign-in under `HOME` and `claude` and `agy` lie outside the service's default `PATH`, add the drop-in `/etc/systemd/system/ap-watch.service.d/path.conf`:

```ini
[Service]
Environment=HOME=/root
Environment=PATH=<the directories of the CLIs>:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin
```

The detector `login` compares the login path with the reading in `login.json`; until it is recorded every pass keeps one finding `no baseline` open. Record it once after the install, as root, with the path of the TOTP secret file (only its presence is read, by `stat`):

```sh
ap watch --record-login --totp-file <absolute path of the TOTP secret file>
```

After a change of the login path made by the user's procedure, record it again with `--replace`; a recorded reading is never replaced without it.

`ap deliver` installs `ap-watch.service`, `ap-watch.timer`, `ap-watch-settings.service`, `ap-watch-settings.timer`, `ap-quota-feed.service` and `ap-quota-feed.timer` with the `ap` that has the verb and enables the timers (section "The unit files"). The drop-in above and the login record stay by hand.

Read the state:

```sh
systemctl list-timers ap-watch.timer ap-watch-settings.timer ap-quota-feed.timer
journalctl -u ap-watch.service -n 5 -o cat            # one answer per pass: detectors, opened, seen, reopened, closed, failed
journalctl -u ap-watch-settings.service -n 3 -o cat   # one answer per hourly settings read
journalctl -u ap-quota-feed.service -n 3 -o cat       # one answer per hourly quota feed
ap status                                             # the open findings, act and urgent first
```

A finding is triaged by the Lead: `dismiss_finding` with a reason, or a unit. A finding `unreadable` of a detector says which source it could not read; that detector closes nothing until it reads again, and escalates to `urgent` at 12 consecutive `unreadable` passes (`state.json` `unreadable`).

Undo: disable the timers and wait until any run that is going on has ended; the unit files stay in place. The findings stay in the store; `/var/lib/agent-platform/watch/` may be removed.

```sh
systemctl disable --now ap-watch.timer ap-watch-settings.timer ap-quota-feed.timer
systemctl is-active ap-watch.service ap-watch-settings.service ap-quota-feed.service   # until all answer inactive or failed, not activating
```

## The API queue

The scheduled systemd units `ap-api-nightly.{service,timer}` and `ap-api-weekly.{service,timer}` were retired and removed from `deploy/` under `hold-api-key-breach-20261126` so `ap deliver` can never re-install or re-enable API-key timers. Historical pass directories under `/var/lib/agent-platform/api/drift/` remain as records; `evals/batch/queue` was removed with the unused batch evaluation code.

Read historical spend if needed:

```sh
echo '{"parameters":{"month":"YYYY-MM"}}' | ont fn api_spend   # the month's spend by job
ap status --all                                       # the findings of batch:drift and watch:credit
```

## The four-hourly measure

`ap-measure-sessions.timer` fires every four hours at `:52:10 UTC` (`02:52:10`, `06:52:10`, `10:52:10`, `14:52:10`, `18:52:10`, `22:52:10`) and `ap-measure-sessions.service` runs one step, `ap measure sessions` with its default `--since` (`specs/ap/measure.md` R19), in `lanes.slice` (`CPUQuota=50%`, `MemoryMax=2600M`, `TimeoutStartSec=1800`, about 1 % of a processor on average) with the role `measure`, so that a run is measured within four hours of its end and `ont fn cost` answers `unmeasured` only for runs started after the last pass. `:52:10` keeps clear of `ap-pg-dump-hot.timer` (every 15 minutes at `*:03,18,33,48:15 UTC`), and the hours avoid the `night.slice` start hours 15Z and 17Z. It has no `Persistent=`: a missed run is caught by the next one. It is the one timer of the measures: no timer runs `ap measure routing`, which the Lead runs by hand (`specs/ap/routing.md` R13).

```sh
systemctl is-enabled ap-measure-sessions.timer                  # enabled after the delivery that installs it
journalctl -u ap-measure-sessions.service -o cat | tail -n 1   # the last pass: failed {} and exit 0
```

Undo of the four-hourly pass: `systemctl disable --now ap-measure-sessions.timer`; the runs it recorded or measured stay.

The routing pass by hand (`specs/ap/routing.md` R9 to R12): it applies nothing without the policy's member `routing`; with it, it opens, sees again, reopens or closes the findings `routing-bar-<runtime>-<model>-<kind>` of the detector `ap-routing`, which bar a tier from a kind of work. Undo of a bar: remove the member `routing` from the policy file (nothing is then refused, held or applied for a tier); a bar is lifted by the Lead's `close_finding` or, for good, `dismiss_finding`.

## The tailnet Ontology server (ont-serve)

`ont-serve.service` runs `/usr/local/bin/ont serve --bind 100.95.133.99:7432` as a long-lived `Type=simple` service (`Restart=on-failure`, `RestartSec=5`, `Nice=10`, `Environment=TZ=UTC`, all eleven R52 confinement lines, and no `Environment=ONT_ROLE=` or `ONT_AGENT=`: `ont serve` authenticates remote peers over Tailscale and never inherits server `ONT_ROLE`). It refuses a request from a web page: a client sends no `Origin`, names the server by the bound `ADDR:PORT` in `Host` (another name needs `--allow-host NAME:PORT` on `ExecStart`), and sends `POST` as `Content-Type: application/json` (`engine/specs/ont/serve.md` R18).

### First delivery of pin-srv

History: this step was done under the retired engine pin; the engine clone it names is no longer made, and an engine is now installed as "An engine change" says.

Because the `ap` installed before `pin-srv` runs `roles_step` before `engine_install`, letting it deliver `pin-srv` directly would write `ts:park-kyungchan@github` into `roles.json` before the new `ont` is installed. Before or right after merging `pin-srv`, stop the timers and install `ont` `3a1eda9f95d731ab3a43ba9afa7336e965c0c04b` first, then run `ap deliver`:

```sh
systemctl stop ap-deliver.timer
systemctl is-active ap-deliver.service       # must be inactive or failed, not activating
bash /var/lib/agent-platform/deliver/ontology-platform/scripts/install-ont.sh install 3a1eda9f95d731ab3a43ba9afa7336e965c0c04b
ont --version                                # ont 0.1.0 3a1eda9f95d731ab3a43ba9afa7336e965c0c04b
ap deliver < /etc/agent-platform/deliver.json
systemctl start ap-deliver.timer
```

With the new `ont` already at the pin, `ap deliver` installs `deploy/roles.json`, the new `ap` (which runs `engine_install` before `roles_step` on all future pin bumps), and `/etc/systemd/system/ont-serve.service`.

### Enable, readback, restart, and undo

`ap deliver` writes `/etc/systemd/system/ont-serve.service` and runs `daemon-reload`, but R50 leaves `.service` activation to the Lead. Enable and start it once, and verify it listens only on the tailnet address:

```sh
systemctl enable --now ont-serve.service
systemctl is-active ont-serve.service        # active
ss -H -ltn '( sport = :7432 )'               # 100.95.133.99:7432 only (never 0.0.0.0 or ::)
```

After any future engine upgrade of `/usr/local/bin/ont`, restart the long-lived daemon so it runs the new binary:

```sh
systemctl restart ont-serve.service
```

Undo:

```sh
systemctl disable --now ont-serve.service
```

### Tailnet ACL grant (user step)

In the Tailscale tailnet policy, admit `park-kyungchan@github` to `tag:vps` on TCP port `7432` only (never `tag:ap-checks`, `tag:ap-stages`, or `*`).

Readback from the user's PC (`kcpalantir-wsl`):

```sh
tailscale nc 100.95.133.99 7432
curl -fsS http://100.95.133.99:7432/healthz
# {"service":"ont-serve","status":"ok","version":"3a1eda9f95d731ab3a43ba9afa7336e965c0c04b"}
```

Readback from `ap-checks` (must fail with a non-zero exit):

```sh
wsl -d ap-checks --exec tailscale nc -w 3 100.95.133.99 7432
```

Undo: remove the TCP 7432 grant from the Tailscale ACL and verify `tailscale nc 100.95.133.99 7432` / `curl -fsS http://100.95.133.99:7432/healthz` from `kcpalantir-wsl` fails.

## The CLI hooks

`deploy/hooks/` holds the `ap request` hook entries for both coding CLIs: `deploy/hooks/agy.json` (`ap-request`: `PreInvocation` and `Stop`) and `deploy/hooks/claude.json` (`UserPromptSubmit` and `Stop`). `scripts/install-content.sh` merges them into every account's hook file during `install`, reads back every target after writing, and restores every target byte-identical on `rollback`:

- Antigravity targets: `/root/.gemini/config/hooks.json` (`AP_GEMINI_HOOKS_FILE`) and `/root/.agy-accounts/<account>/.gemini/config/hooks.json` (`AP_AGY_ACCOUNTS_DIR`) for each account with an existing `.gemini/config` directory (skipping symlinks already pointing at `/root/.gemini/config/hooks.json`). Only the `ap-request` key is merged so sibling entries such as `herdr` stay byte-identical.
- Claude Code targets: `/root/.claude/settings.json` and the `settings.json` of any other Claude Code account configured in `/etc/agent-platform/policy.json` (`AP_CLAUDE_SETTINGS_FILES`, colon-separated). Only the `hooks` key is merged (preserving `env`, other top-level keys, other event keys, and sibling entries such as `herdr` inside `UserPromptSubmit`/`Stop`).
- Kept copies and security: before editing any hook file, `scripts/install-content.sh` writes `<tarball>.hooks` and `<tarball>.hooks.sha256` with mode `0600` under the `0700` backup directory and reads them back. For a Claude Code `settings.json`, the kept copy holds only the prior value of the `hooks` key (never `env` or the rest of the file) and is never printed. `scripts/install-content.sh rollback-check <tarball>` validates both the tarball and `<tarball>.hooks` without touching any target; a second `install` when all hook keys already match writes no hook file and reports `hooks=same`.
- Override scoping: each hook target takes its host default only when `AP_CONTENT_DST` is unset; when `AP_CONTENT_DST` is set (tests and scratch roots), hook targets default to empty unless explicitly named via `AP_GEMINI_HOOKS_FILE`, `AP_AGY_ACCOUNTS_DIR`, or `AP_CLAUDE_SETTINGS_FILES`. A missing `deploy/hooks/` directory or an empty target set skips the hook step without refusing.
- Drift and read-back: `ap deliver` alone does not see a drifted hook file, because `ap deliver` checks `ap --version` and the commit's content manifest (`content/SHA256SUMS` when present, else computed from the Git tree of `content/`) and ends `current` without calling `scripts/install-content.sh` when both already match `origin/main`. To check whether a CLI update or manual edit rewrote a hook file, run `bash scripts/install-content.sh check` (prints `same` with exit 0, or `differs <path> <reason>` with exit 1 without printing file contents); the next `scripts/install-content.sh install <commit>` (or the next merge delivery) restores any drifted hook key.

## Pupil-terms roster

`ap-pupil-terms.service` runs `scripts/ap-pupil-terms` once a day at 05:10 UTC (and two minutes after its timer is first enabled) to maintain `/var/lib/agent-platform/private/pupil-terms/roster.json` (mode `0600` inside `0700` directories `private` and `pupil-terms`). The file is a JSON array of objects with `student_name` and/or `student_id` containing every pupil's name, slug (with `-`/`_` variants), and id (at least 6 characters, in both the store and the legacy files) from both `history` and `heads` (retracted rows included) of the live academy store—SQLite or PostgreSQL, as named by `backend.json` beside `--academy-db`, read in one statement via `scripts/ap_pupil_store.py` (using `read_backend_marker` and `pg_query_unix` from `scripts/ap-storage-check`; so pupils who left stay in the list)—plus the legacy capture roster files when present, excluding ordinary placeholders. It also reads `--second-names` (default `/var/lib/studio/export/names.json`: a regular, non-symlink JSON list of strings, at most 1 MiB) and, when present, writes `roster-studio.json` beside `roster.json` (mode `0600`, using the same writer; names as `student_name`, values of digits, spaces and hyphens only as `student_id` with and without hyphens, at least 2 characters after trimming, placeholders excluded). When the second source is absent and `roster-studio.json` exists, it is the fault `second_names_absent` and the existing file stays as it is and is still used. It also reads `--lms-cache` (default `/var/lib/academy-read/edu-ops/edu-ops-cache.sqlite`, read-only while edu-ops writes it) and writes `roster-lms.json` in the same way: the pupils' names of the LMS (`student_name`, `studentName`, and `user_name` in a list `students`), at least 3 characters, without placeholders and the owner's name; a source that is absent, unreadable or holds fewer than 100 such names is a fault. **A name never leaves a list:** a term that a source no longer holds stays in all three (the cache ends after a time, the pupils' records do not); only a name that `LMS_NOT_PUPILS` says is no pupil's goes. In the private clone `academy-platform`, where an ordinary word of an old text equals one of these names, this list is only counted (`lms_files`); everywhere else a hit fails the run. The server's Git hooks (`host/git/hooks/`) read `roster*.json` to refuse a commit and a push holding a pupil's name or id. Passing `--check-store` reads the live store for `--academy-db` without writing, locking, or scanning, prints one JSON line (`{"ok":true,"store":"sqlite"|"postgresql","pupils":<n>}` or `{"ok":false,"error":{"code":"<code>"}}`), and exits 0 or 1.

After updating the lists (only when bytes change, under a lock and atomic rename), the script scans `origin/main` as last fetched (no network) in every Git clone directly under `/root/workspace/platforms` and in `/root/workspace/external/reference-docs` via `git grep -a -F -c -z -f <0600 temp file>` (counting file contents, both text and binary, and not file names) and prints one JSON line of counts only (`pupils`, `terms`, `second_terms`, `lms_terms`, `written`, `faults`, `repos`; never a path, term, name, id or slug). The first list is searched as before; a term of the second or third list counts only where the character before it is not a Hangul syllable (U+AC00..U+D7A3), because a term is known to occur inside a longer word of an old source file. Clones listed in `RETIRED_REPOS` (`education-dc-gang-a`, whose repository no longer exists on GitHub) are still counted with `status: "retired"` and never fail the run on hits.

Read a run with `journalctl -u ap-pupil-terms.service -n 5 -o cat`. An exit 1 fails the unit (so `ap watch` opens `failed ap-pupil-terms.service`) and means one of the following:

- Stderr and the member `faults` name the code of a source (`store_moved`, `store_unreadable`, `store_empty`, `old_file_unreadable`, `second_names_unreadable`, `second_names_absent`, `lms_names_unreadable`, `lms_names_few`, `target_unreadable`, `terms_dropped`, `write_failed`): the list of that source was not overwritten and is searched as it stands; the other lists were brought up to date and the scan ran (`pupils` is null when the academy store was not read). `store_moved` fires (checked before opening the store, after reading the rows, and again before writing) when `backend.json` beside the store is unreadable, invalid JSON, has extra or repeated members, is oversized (> 4096 bytes), a symbolic link (including a dangling one), a non-regular file, names a backend other than `sqlite` or `postgresql`, or changes during the run. A valid `postgresql` marker is read directly over its Unix socket (peer auth, no fallback to SQLite). `store_unreadable` fires when the named store cannot be read, the SQLite file is missing or a link, the domain (the stem of `--academy-db`) is absent from a PostgreSQL marker, or a row is not of the expected form. `store_empty` fires when no pupil is found. Do not remove `backend.json` by hand: inspect `docs/runbooks/ap-pg.md` and `scripts/ap-academy-move status`, and repair an unexpected or invalid marker first. `second_names_unreadable` fires when `--second-names` is unreadable, a symlink, non-regular, larger than 1 MiB, empty (or only placeholders/short values), or not a JSON list of strings; any existing `roster-studio.json` stays untouched. `second_names_absent` fires when `--second-names` is absent while `roster-studio.json` exists; the existing file stays untouched and is still searched. `lms_names_unreadable` fires when `--lms-cache` is unreadable, a symlink, no SQLite file, absent, or holds a payload that is no JSON, and `lms_names_few` when it yields fewer than 100 names; any existing `roster-lms.json` stays untouched. `terms_dropped` says that the academy store or the legacy files no longer hold a term of `roster.json`: the term stays in the list and new ones are added. It also fires when the legacy capture files are removed while a pupil stands only in them. Fix the unreadable input or investigate why a term disappeared, then re-run `systemctl start ap-pupil-terms.service`.
- Stderr names `scan_failed`, and there is no line on stdout: this happens **after** the list was written (for example, the platforms directory is missing or cannot be listed, or the scan pattern temp file could not be created), so it does **not** belong to "nothing was overwritten". Fix the platforms directory or scratch directory permissions and re-run `systemctl start ap-pupil-terms.service`.
- Stdout shows an active repository with `files > 0` or `lines > 0` (or `status: "error"`, including a non-1 `git rev-parse` failure or an `--extra-repo` that is not a clone): `origin/main` of that repository holds a term from the list (or its scan errored). Do not print matching lines or terms into logs or tickets; inspect the named repository locally as root using the roster file (with `git grep -a -F -f` against a `0600` temp file removed afterward) and escalate to the owner for removal and history remediation.

## Count across the wall

When `failed ap-wall-count.service` opens, read the numbers with `journalctl -u ap-wall-count.service -n 5 -o cat`. With `rose`, look which files hold a name of the other academy: `python3 -I -B scripts/ap-wall-count --paths` from the checkout names them on stderr, listed terms masked (about ten minutes). A real name of the other academy is taken out by the program that owns the file; namesakes stay. Then `python3 -I -B scripts/ap-wall-count accept --at <at>`, with the `at` of the answer you looked at, takes that count as the new limit (without it, or when a newer count stands there, it prints the last one and accepts nothing), and the next nightly run closes the finding. The first run has no accepted count, so it opens one. With `fault` there is no count: mend what the code names.

## PC battery guard

`ap-battery-guard.service` runs `scripts/ap-battery-guard` under `Environment=ONT_ROLE=watch` (dropping `ONT_ROLE` and `ONT_AGENT` and claiming `lead` only for `set_hold` on host `pc`, matching `ap-cloud-cost` `gate.py`) with `PATH` including `/root/.local/bin` (for `herdr`) and state, lock, and log under `/var/lib/agent-platform/battery-guard` (`StateDirectory=agent-platform/battery-guard`, `StateDirectoryMode=0700`). Its `[Unit]` carries `ConditionPathExists=!/run/systemd/transient/lead-battery-guard.service` so `ap deliver`'s `enable --now` does not start it alongside the live transient `lead-battery-guard.service`; the script also takes a non-blocking exclusive `flock` on `AP_BATTERY_LOCK` (default `/var/lib/agent-platform/battery-guard/guard.lock`) and exits `0` when already held. After every incident, the guard clears `state.json` (or replaces it with only `cooldown_until` while a 10-minute pause runs, so the pause survives a restart; a damaged `cooldown_until` is ignored without stopping the watch) and returns to normal watching in the same process—no re-arm by hand is needed (it exits only on a signal, an unusable lock or corrupt incident state file, or when another instance holds the lock). A new incident still needs two fresh low readings, and the next incident waits until mains was seen in between, or 2 minutes after a shutdown command that failed (in memory), or 10 minutes when the PC still answers on battery after the wait (owner cancel or shutdown that did not run); `"PC is off"` is concluded only after 4 failed reads over at least 60 s. A guard that resumes with `shutdown_asked` set and `shutdown_rc` unknown treats that shutdown as pending for 150 s (120 s countdown + 30 s reserve), polling through unreadable reads and retrying `shutdown /a` on transient `-1`/`255` failures until it succeeds, Windows reports no shutdown pending (`1116`/`92`), or the deadline passes.

After every reading it also writes `contact.json` beside `state.json`: when the PC was last asked, when it last answered, and its last absence (`specs/ap/status.md` R71 (f)). `ap status pc` prints it; no decision of the guard reads it, and deleting it loses only the last absence.

Once the unit is delivered, perform the cutover by hand:

```sh
systemctl stop lead-battery-guard.service && systemctl start ap-battery-guard.service
```

Check `systemctl status ap-battery-guard.service` and confirm `state.json` (when an incident is active) and `battery.log` under `/var/lib/agent-platform/battery-guard`.

## Login alarm

`ap-login-alarm.service` runs `scripts/ap-login-alarm` every five minutes (`specs/ap/login-alarm.md`) to mail the owner in Korean via the Hostinger Mail MCP server when a root or SSH login, failed login, authentication file change, or tailnet node/lock-key change occurs. Config (`/root/.config/hostinger-mail/config.json`) and `token_file` are read with `O_NOFOLLOW` only when owned by root with mode `0600`. State (`state.json` and `shadow.key`, and `refused-<digest>.txt` when the mail service refused a text and only the counts went out, mode `0600`) lives in `/var/lib/agent-platform/login-alarm`.

Undo: `systemctl disable --now ap-login-alarm.timer`; the unit files and `/var/lib/agent-platform/login-alarm` stay, and `ap watch` reports the timer as late until it runs again or its row is taken out.

## Morning mail

`ap-morning.service` runs `scripts/ap-morning --send` once a day at 22:00:00 UTC (07:00 in Korea) to mail the owner in plain Korean via Hostinger Mail MCP (`specs/ap/morning.md`), reading the store with `Environment=ONT_ROLE=verifier` (`ont search`, `ont around` and `ont log`) and keeping `state.json` (mode `0600`) in `/var/lib/agent-platform/morning`. Config (`/root/.config/hostinger-mail/config.json`) and `token_file` are read as in `specs/ap/login-alarm.md`.

Exit codes (`specs/ap/morning.md` R1): `0` means sent or already sent today; `1` means the mail surely did not leave, so `Restart=on-failure` retries every `RestartSec=120` up to `StartLimitBurst=4` in `StartLimitIntervalSec=2400`; `2` means the mail left although a source was not read; `3` means it is not known whether the mail left. `RestartPreventExitStatus=2 3` ensures `2` and `3` are never retried, leaving the unit failed for `ap watch`.

Undo: `systemctl disable --now ap-morning.timer`; the unit files and `/var/lib/agent-platform/morning` stay, and `ap watch` reports the timer as late until it runs again or its row is taken out.

## Places

`ap-place.service` runs `scripts/ap-place pass` once a day (`specs/ap/place.md`). Read the list with `python3 -I -B scripts/ap-place` (it looks anew, which takes minutes) or in `/var/lib/agent-platform/place/list.json`. A worktree that went is brought back by the `undo` of its last line in `/var/lib/agent-platform/place/gone.jsonl` (when its branch is gone too, `worktree add --detach` with the line's `head`). `git worktree lock <path>` keeps one that has landed; do not lock another agent's. Exit `1`: a source was not read, or Git refused a removal; the list names it.

Undo: `systemctl disable --now ap-place.timer`, and `systemctl stop ap-place.service` for a pass that runs; `ap watch` reports the timer as late until it runs again or its row is taken out. A hold on the host whose effect names a directory stops the removals below it, `/root/workspace/work` all of them, also those left of a pass that runs; the list goes on. A hold that names neither an absolute path nor a worktree or its repository by name, such as "no worktree is cleared" or "`work/host` is frozen", stops none.

## Shelf

`ap-shelf.service` runs `scripts/ap-shelf pass` once a day (`specs/ap/shelf.md`). The last line of `journalctl -u ap-shelf.service -o cat` before systemd's own is its JSON summary: `free_before`, `free_after`, `units`, `bytes`, and under `reasons` how many units stay and why. The state of each unit that left stands in `/var/lib/agent-platform/shelf/cards.jsonl`. Exit `3` (a unit in both places, or the index not copied to Drive) leaves the unit failed for `ap watch`; a pass that ends after three failed groups exits `0` and names their codes under `reasons`.

Stop: `touch /var/lib/agent-platform/shelf/STOP` (a running pass starts no further group; a group already in hand, up to 200 units or 1 GB, or one larger unit alone, is still finished, its deletions included), and `systemctl stop ap-shelf.service` to stop a running pass at once (the next pass settles what is half moved, R19); `disable --now` on the timer stops no running pass. Undo: `systemctl disable --now ap-shelf.timer`, `ap-shelf get <id> --back` for what left; `ap watch` reports the timer as late until it runs again or its row is taken out.
