# deploy: the timer of `ap deliver`

The files of this directory make `ap deliver` run with no session in the path. The contract of the command, its request, its ends and its records: `crates/ap/README.md`, section "Delivery".

| File | What it is | Where it lies on the host |
| --- | --- | --- |
| `ap-deliver.service` | Two runs of `/usr/local/bin/ap deliver`, one after the other, each with the host's request on stdin: the second installs what landed during the first (`specs/ap/deliver.md` R84) (`Type=oneshot`, in `agents.slice`, which holds the host's CPU and memory limits; `Nice=10`; at most an hour for each run). `SuccessExitStatus=2`: a refusal (exit 2, nothing installed) is no failure of the unit and the second run follows it; the exits 3, 4 and 5 fail it and end it | `/etc/systemd/system/ap-deliver.service` |
| `ap-deliver.timer` | Starts the service ten minutes after boot and ten minutes after each run ended | `/etc/systemd/system/ap-deliver.timer` |
| `deliver.json` | The timer's request of this host: `repository`, `url`, `state` (`/var/lib/agent-platform/deliver`), `build_lock` (the build lock `scripts/install-ap.sh` names), `build_wait_seconds: 480` (wait up to eight minutes for that lock), `etc` (this repository itself, `park-kyungchan/lifecycle-platform`: delivery also runs `host/scripts/install-etc.sh` of the tip it delivered, which installs the host's configuration files from `host/etc/`, section "The configuration files"), and `pc` (the PC checks account `apcheck@ap-checks`, host `pc`, and target `/home/apcheck/.cargo/bin/ont`: delivery pushes the host's `ont` binary to the checks account when the PC is reachable, section "The PC checks engine"). It has no `by` and no `reason`: that is the timer's form. It has no member `engine`: every call installs the engine of `engine/` of the tip and a higher version of `ontology/work.schema.json` (section "The engine and the schema"); a request that still carries `engine` is accepted and the member ignored (`specs/ap/deliver.md` R14) | `/etc/agent-platform/deliver.json` |
| `sysusers.d/agent-platform.conf` | System accounts for agent-platform services (`ap-rule` `970:970`, `ap-stage` `971:971`, `/nonexistent`, `/usr/sbin/nologin`, locked password): applied idempotently by `scripts/install-ap.sh` via `systemd-sysusers` during `ap deliver` (before `mv` of the new `ap` binary, without adding a `deploy/*.service` file that would conflict with `specs/ap/deliver.md` R52) and read back against `passwd` and `group` | Host `/etc/passwd`, `/etc/group`, `/etc/shadow`, `/etc/gshadow` (via `systemd-sysusers`) |
| `orchestrate-rules.json` | The declared rules of `ap orchestrate` that apply an action effect: `unit-used-on-install` and `unit-used-on-run`, the effect `unit:used` (`specs/ap/orchestrate.md` R21), and `deliver-run-on-merge`, the effect `deliver:run` (R22), each shipped with `enabled` false; section "The orchestrate rules" | Not installed: a Lead registers a rule from the checkout with `ap orchestrate rule` |
| `ap-storage-check.service` | Daily read-only run of `scripts/ap-storage-check --record /var/lib/agent-platform/storage-check.jsonl --fail-on-measurement-failure` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `CPUQuota=15%`, `Environment=ONT_ROLE=verifier`, R52 confinement lines; exits 1 only when `measurement_failed` is non-empty so `ap watch`'s `services` detector reports `failed ap-storage-check.service`, while Stage 3 triggers keep `status: "warn"` in the record and exit 0, and `ap watch`'s `storage` detector opens a finding per met trigger) | `/etc/systemd/system/ap-storage-check.service` |
| `ap-storage-check.timer` | Starts `ap-storage-check.service` daily at 03:20 UTC (`OnCalendar=*-*-* 03:20:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-storage-check.timer` |
| `ap-store-archive.service` | Daily retention of the work store: `scripts/ap-store-archive --store /var/lib/ontology-platform/ont/v2/work.sqlite --out /var/lib/agent-platform/store-archive --prune --confirm --backup-config /etc/agent-platform/backup.json` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `CPUQuota=25%`, `TimeoutStartSec=3600`, `UMask=0077`, no `ONT_ROLE`: it never invokes `ont`, R52 confinement lines; no `--vacuum`; section "The store's retention") | `/etc/systemd/system/ap-store-archive.service` |
| `ap-store-archive.timer` | Starts `ap-store-archive.service` daily at 04:10 UTC (`OnCalendar=*-*-* 04:10:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-store-archive.timer` |
| `ap-pg-archive-fn-calls.service` | Daily R43-pure 3-Rule cold-archive of PG17 `fn_calls`: `scripts/ap-pg-archive-fn-calls --domain work --days 30 --out /var/lib/agent-platform/pg-fn-calls-archive --prune --confirm` (`ConditionPathExists=/var/lib/ontology-platform/ont/v2/backend.json`, `Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `CPUQuota=25%`, `TimeoutStartSec=3600`, `UMask=0077`, no `ONT_ROLE`: it never invokes `ont`, R52 confinement lines) | `/etc/systemd/system/ap-pg-archive-fn-calls.service` |
| `ap-pg-archive-fn-calls.timer` | Starts `ap-pg-archive-fn-calls.service` daily at 04:20 UTC (`OnCalendar=*-*-* 04:20:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-pg-archive-fn-calls.timer` |
| `ap-pg.service` | PostgreSQL 17 with pgvector: `docker run --rm` of the container `ap-pg` from `pgvector/pgvector` pinned by digest, data in `/var/lib/agent-platform/pg/data`, `--publish 127.0.0.1:5432:5432` only, `--memory 1536m --memory-swap 1536m`, `--oom-score-adj -500`, `--cpus 1`, `shared_buffers=384MB`, `maintenance_work_mem=256MB`, `POSTGRES_PASSWORD_FILE` of a throwaway bootstrap in `RuntimeDirectory=ap-pg`, `--volume /run/ap-pg/socket:/var/run/postgresql` (the server's Unix socket `/run/ap-pg/socket/.s.PGSQL.5432`); `ExecStartPre` `scripts/ap-pg prepare`, `ExecStartPost` `scripts/ap-pg roles`, `Restart=on-failure`, no `ONT_ROLE`, R52 confinement lines, `WantedBy=multi-user.target` (section "PostgreSQL (ap-pg)") | `/etc/systemd/system/ap-pg.service` |
| `ap-pg-dump.service` | Daily `scripts/ap-pg dump`: `pg_dump -Fc` of every database into `/var/lib/agent-platform/pg/dumps/ap-pg-<UTC stamp>.dump`, the newest 3 kept (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `TimeoutStartSec=3600`, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-pg-dump.service` |
| `ap-pg-dump.timer` | Starts `ap-pg-dump.service` daily at 03:40 UTC (`OnCalendar=*-*-* 03:40:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-pg-dump.timer` |
| `ap-pg-dump-hot.service` | Every-15-minute `scripts/ap-pg dump-hot`: `pg_dump -Fc -N public` of every non-scratch database into `/var/lib/agent-platform/pg/dumps/ap-pg-hot-<UTC stamp>.dump`, tiered retention (`8` recent, `24` hourly, `3` daily) with 10 GiB free-space floor (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `TimeoutStartSec=900`, no `ONT_ROLE`, R52 confinement lines) | `/etc/systemd/system/ap-pg-dump-hot.service` |
| `ap-pg-dump-hot.timer` | Starts `ap-pg-dump-hot.service` every 15 minutes (`OnCalendar=*-*-* *:00,15,30,45:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-pg-dump-hot.timer` |
| `ap-disk-series.service` | Daily run of `scripts/ap-disk-series --output /var/lib/agent-platform/measure/disk.jsonl` (`Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `TimeoutStartSec=3600`, R52 confinement lines; appends `/` size/used/free bytes plus overall and per-root top five subdirectories under the twelve default roots via bounded `du -x`; exits 1 on measurement failure so `ap watch` opens `failed ap-disk-series.service`; non-destructive `ExecStartPost=-` runs `scripts/ap-disk-archive-hook` (`upload --verify`, `plan`, and ciphertext `upload` to `gdrive-lifecycle:` only when `/` free `<30 GiB` or reclaimable `>=1 GiB`, skipping classes with an `uploaded`, `verified` or `restorable` record, never `prune`)) | `/etc/systemd/system/ap-disk-series.service` |
| `ap-disk-series.timer` | Starts `ap-disk-series.service` daily at 03:30 UTC (`OnCalendar=*-*-* 03:30:00 UTC`, `Persistent=true`) | `/etc/systemd/system/ap-disk-series.timer` |
| `ap-load-series.service` | One run a minute of `scripts/ap-load-series --output /var/lib/agent-platform/measure/load.jsonl` (`Type=oneshot`, `Slice=agents.slice` and `Nice=19` as `ap-disk-series.service`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `TimeoutStartSec=50`, no `ONT_ROLE`, R52 confinement lines; appends `{at, load1, cpus, agents_slice}` and keeps 30 days, section "Minute load series") | `/etc/systemd/system/ap-load-series.service` |
| `ap-load-series.timer` | Starts `ap-load-series.service` at second 0 of every minute (`OnCalendar=*-*-* *:*:00 UTC`, `AccuracySec=1s`, `Persistent=false`) | `/etc/systemd/system/ap-load-series.timer` |
| `ap-local-hygiene.service` | Daily Tier 3 rebuildable local hygiene (`scripts/ap-local-hygiene --dry-run`, `PrivateTmp=no`, `ProtectSystem=full`, hyphen-prefixed `ReadWritePaths=-...`, `ONT_ROLE=watch`, metadata-only `hygiene-last.json` + `record_service_pass`; requires root-owned mode-`0644` `/etc/agent-platform/protected-worktrees.json` provisioned before first run) | `/etc/systemd/system/ap-local-hygiene.service` |
| `ap-local-hygiene.timer` | Starts `ap-local-hygiene.service` daily at 04:15 UTC (`OnCalendar=*-*-* 04:15:00 UTC`, `AccuracySec=1s`, `Persistent=true`) | `/etc/systemd/system/ap-local-hygiene.timer` |
| `ap-size-report.service` | Daily read-only run of `scripts/ap-size-report` (`Type=oneshot`, `Slice=agents.slice`, `Nice=19`, `IOSchedulingClass=idle`, `CPUQuota=15%`, `TimeoutStartSec=300`, no `ONT_ROLE`, R52 confinement lines + `ProtectSystem=full`; appends `{at, work_backend, domains, agents_slice}` to `/var/lib/agent-platform/measure/size-report.jsonl` and keeps 30 days, section "Daily size report") | `/etc/systemd/system/ap-size-report.service` |
| `ap-size-report.timer` | Starts `ap-size-report.service` daily at 03:50 UTC (`OnCalendar=*-*-* 03:50:00 UTC`, `AccuracySec=1s`, `Persistent=true`) | `/etc/systemd/system/ap-size-report.timer` |
| `ap-bypass-audit.service` | Hourly run of `scripts/ap-bypass-audit` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `CPUQuota=15%`, `TimeoutStartSec=600`, `Environment=ONT_ROLE=watch`, `Environment=HOME=/root`, R52 confinement lines; `specs/ap/watch.md` R55): reads with the host's `gh` login, read-only, the rule suites of `main` of the last day of `park-kyungchan/lifecycle-platform`, `park-kyungchan/academy-platform` and `park-kyungchan/lifecycle-corpus`, keeps those whose result is `bypass`, and for each one the store does not hold yet opens the finding `bypass-<repo name>-<rule suite id>` (kind `security`, severity `act`, detector `watch:bypass-audit`, evidence the rule suite's URL) with `open_finding`, claiming `watch` in the request; a Lead closes it with the owner's word. It never edits a ruleset; exits 1 when a repository could not be read or an apply failed, so `ap watch` opens `failed ap-bypass-audit.service`. Read a run with `journalctl -u ap-bypass-audit.service -n 3 -o cat` (one JSON line of counts) | `/etc/systemd/system/ap-bypass-audit.service` |
| `ap-bypass-audit.timer` | Starts `ap-bypass-audit.service` every hour at :15 (`OnCalendar=*:15:00`, `Persistent=false`; the window of one day is read again each hour) | `/etc/systemd/system/ap-bypass-audit.timer` |
| `ap-credit-feed.service` | Hourly run of `scripts/ap-credit-feed` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `CPUQuota=15%`, `Environment=ONT_ROLE=watch`, R52 confinement lines): reads the Cloud Billing standard usage cost export (dataset `billing_export` of the host's gcloud project, all projects of the billing account) with root's Google ADC, each query a job whose result goes to the table `credit_feed_result` of that dataset (a query without a destination makes a hidden result dataset whose grant the organization's domain-restricted sharing refuses) and writes each GCP credit pool of the host file `/etc/agent-platform/credit-feed.json` (`{"pools":{"<pool>":{"credit_id","start","anchor"?:{"remaining","at"}}}}`, by hand, never in this repository; an anchor is a remainder read in the Console, used when the export begins after the credit's start) its remainder (original of its `remaining_units` minus the export's credits of exactly that credit id) by `upsert_credit_pool`, claiming `watch` in the request; a pool the export does not cover from its start is left unchanged and the run exits 1, so `ap watch` opens `failed ap-credit-feed.service` | `/etc/systemd/system/ap-credit-feed.service` |
| `ap-credit-feed.timer` | Starts `ap-credit-feed.service` every hour at :45 (`OnCalendar=*:45:00`, `Persistent=false`) | `/etc/systemd/system/ap-credit-feed.timer` |
| `ap-dashboard-feed.service` | Fail-closed push publisher installed outside `/root` at `/usr/local/bin/ap-dashboard-feed` with `--schema /usr/local/share/agent-platform/lifecycle-arch-snapshot-v1.schema.json` (`Type=oneshot`, `MemoryMax=128M`, `CPUQuota=15%`, no `ONT_ROLE`, R52 confinement lines + `ProtectSystem=full` + `ProtectHome=yes`, `ConditionPathExists=` guards on Phase 1b secrets): calls `kcpalantir_feed.read_snapshot()` (`SECURITY DEFINER`, zero `SELECT` on `work.*`), adds the open alerts of `ap watch` (`alerts.json`, `specs/ap/watch.md` R57), validates JSON Schema + PII/secret/KRW/domain tripwire, and posts via Cloudflare Access Service Auth + HMAC-SHA256. Every run posts, because the snapshot's time is the host's heartbeat: the Worker of `kcpalantir-dashboard` sends the owner's LINE message when it stops or when an alert opens or closes. A value the feed does not measure is null. A failed run is tried again at most twice (`Restart=on-failure`). `ap deliver` installs the unit files and not the program: after a merge that changes `scripts/ap-dashboard-feed` or the schema, a person installs both together, `install -m 0755 scripts/ap-dashboard-feed /usr/local/bin/` and `install -m 0644 schemas/lifecycle-arch-snapshot-v1.schema.json /usr/local/share/agent-platform/` | `/etc/systemd/system/ap-dashboard-feed.service` |
| `ap-dashboard-feed.timer` | Starts `ap-dashboard-feed.service` every five minutes, two minutes after each `ap watch` pass (`OnCalendar=*-*-* *:03/5:30 UTC`, `Persistent=false`; 288 pushes a day, at most 864 with every retry, under the 1,000 KV writes/day free-tier cap; skipped cleanly by `ConditionPathExists=` until Phase 1b secrets exist) | `/etc/systemd/system/ap-dashboard-feed.timer` |
| `ap-restore-drill.service` | Monthly run of `scripts/restore-drill.sh` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `IOSchedulingClass=idle`, `UMask=0077`, `Environment=ONT_ROLE=measure`, R52 confinement lines; sweeps stale `/dev/shm/ap-restore-drill.*` dirs, decrypts newest remote `work-*.sqlite.gpg` in an ephemeral `0700` `/dev/shm` directory using the Secret Manager key, checks SHA-256 prefix, `PRAGMA integrity_check` and row counts, cleans up via `trap` and `ExecStopPost`, and records one `eval_run`; exits non-zero on failure so `ap watch` opens `failed ap-restore-drill.service`) | `/etc/systemd/system/ap-restore-drill.service` |
| `ap-restore-drill.timer` | Starts `ap-restore-drill.service` monthly on day 1 at 04:00 UTC (`OnCalendar=*-*-01 04:00:00 UTC`, `RandomizedDelaySec=1h`, `Persistent=true`) | `/etc/systemd/system/ap-restore-drill.timer` |
| `ap-merge.service` | One run of `/usr/local/bin/ap merge run` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `Environment=ONT_ROLE=train`, `Environment=HOME=/root`, `PATH` of `ap-work.service`, R52 confinement lines, `SuccessExitStatus=10`, no `TimeoutStartSec` so a run can wait `merge.check_minutes` per merge) | `/etc/systemd/system/ap-merge.service` |
| `deploy/hooks/` | Hook entries for Antigravity (`agy.json`) and Claude Code (`claude.json`), merged at each target's hook key by `scripts/install-content.sh` (section "The CLI hooks") | `/root/.gemini/config/hooks.json`, `/root/.agy-accounts/<account>/.gemini/config/hooks.json`, `/root/.claude/settings.json` (and every Claude Code account's `settings.json`) |
| `ap-merge.timer` | Fallback sweep starting `ap-merge.service` one minute after boot and one minute after each run ended | `/etc/systemd/system/ap-merge.timer` |
| `ap-record-triage.timer` | Starts `ap-record-triage.service` (`ap watch --triage-records`, `specs/ap/watch.md` R54) two minutes after it is enabled (`OnActiveSec=2min`, so that `ap deliver`'s `enable --now` of this new timer runs the triage once after its delivery) and one day after each run began (`OnUnitActiveSec=1d`); read the run with `journalctl -u ap-record-triage.service -n 3 -o cat` (one JSON line of counts) | `/etc/systemd/system/ap-record-triage.timer` |

The build lock is one file for every repository of the host, `/var/lib/agent-platform/build.lock`: the `check` of each repository and the installers that build (`scripts/install-ap.sh` and `engine/scripts/install-ont.sh` here) take it. The `check` of `academy-platform` also makes its fixture directory beside the lock, so a directory `edu-check.*` under `/var/lib/agent-platform` belongs to a running check of that repository and is removed when it ends.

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

What stays by hand: the first enable of `ap-deliver.service` and `ap-deliver.timer` on a new host (section "Enable"), `/etc/agent-platform/deliver.json`, `scripts/backup-store.sh` (section "The store's backup"), the drop-ins `<name>.service.d/`, `ap watch --record-login` (section "The watch") and `tailscale serve` (section "The status page").

## The runners

`ap deliver` also installs the three runners of the commit it delivers (`specs/ap/deliver.md` R77 to R79): `scripts/ap-adhoc-run`, `scripts/ap-batch-claude` and `scripts/ap-batch-vertex`, read from the clone's objects (blobs of mode 100755 only), to the directory of the target `ap` (`AP_INSTALL_DIR`, `/usr/local/bin`), so that `ap-adhoc-run --help`, `ap-batch-vertex describe` and `ap-batch-claude describe` by name on `PATH` are the merged runners. The step runs in each call that ends `installed` or `current` (after the configuration step and before the checkouts) and in a Lead's rollback that ends `installed` (it installs the runners of the commit rolled back to), under `AP_INSTALL_LOCK` (`/run/lock/ap-install.lock`, taken without waiting). A file is written, through a temporary name with mode 0755, when the host has none, or its bytes are those of the delivered commit with another mode, or its bytes are those of the file at the commit the call came from or at any commit of that commit's first-parent chain; a host copy with any other bytes, a link or a directory is left as it is. The step never changes the call's end, outcome, code or exit, and it removes no host file. So the first call of a merged `ap` after the merge's delivery (the timer's next run, about ten minutes) writes the runners; in those minutes a session whose `describe` by name exits non-zero calls the script in the delivery clone, `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/<name> describe`.

Where a Lead reads the result, for every end: the member `scripts` of the record (`journalctl -u ap-deliver.service -o cat | grep '"scripts":\[' | tail -n 1`): one row per runner, `{"name","before","after","result"}` (the SHA-256 of the host's copy before and after the step), with the result `same`, `written`, `host_differs` (the host's copy is a hand edit, a link or a directory: compare it with `git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:scripts/<name>`, then copy the installed commit's file over it by hand with mode 0755, or leave it), `absent` (the delivered commit has no 100755 blob of that name), `busy` (the lock was held; the next call tries again) or `failed` (the clone could not answer, or the write or the read-back failed; the next call tries again). `scripts` is null when the step did not run. The step sets no code, so no attempt, exit or detector shows its result: read the rows. Check by hand that the host's copy is the delivered commit's: `sha256sum /usr/local/bin/ap-batch-*` against `git -C /var/lib/agent-platform/deliver/lifecycle-platform show <installed commit>:scripts/<name> | sha256sum`, and `ap-batch-vertex describe` exits 0 with `source` `tool`.

Each `deploy/*.service` carries the confinement lines of `specs/ap/deliver.md` R52 in `[Service]` (`NoNewPrivileges=yes`, the `Protect*` lines, and `ProtectSystem=full` but in `ap-deliver.service`, which writes `/usr/local/bin` and `/etc/systemd/system`). They reach the host like any change of a unit file. A service that fails under them is repaired by a Lead's rollback call or by a merge, called from a session (section "A Lead's call"): a Lead's call does not run under the unit's lines.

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

Each service that applies to the store or reads it with a role has one line `Environment=ONT_ROLE=<role>` (`specs/ap/roles.md` R4): `ap-work` `dispatch`; `ap-orchestrate` `dispatch`; `ap-deliver` `deliver`; `ap-watch`, `ap-watch-settings`, `ap-quota-feed`, `ap-credit-feed` and `ap-bypass-audit` `watch`; `ap-measure-sessions` `measure`; `ap-restore-drill` `measure` (records `eval_run` via `record_eval_run`); `ap-storage-check` `verifier` (read-only `ont describe`); `ap-merge` `train` (`specs/ap/merge.md` R3); `ont-backup.service`, `ont-serve.service`, `ap-disk-series.service`, `ap-load-series.service`, `ap-size-report.service`, `ap-dashboard-feed.service` and `ap-store-archive.service` and `ap-pg-archive-fn-calls.service` have none (`ont serve` authenticates remote peers over Tailscale and never inherits server `ONT_ROLE`; `ap-disk-series.service`, `ap-load-series.service` and `ap-size-report.service` do not invoke `ont`; `ap-dashboard-feed.service` invokes no `ont` and calls only `kcpalantir_feed.read_snapshot()` as PG17 role `kcpalantir_ro`; `ap-store-archive.service` writes the store's file directly, the named exception of ADR-001 section 5, and invokes no `ont`; `ap-pg-archive-fn-calls.service` archives PG17 `fn_calls` directly over the Unix socket with peer auth and invokes no `ont`). It is the role of the service's function calls and of a program it runs that is not `ap`; `ap` names its own role in each apply (R3). The roles of the grants, and `academy` (the role of the Academy's domain, for `uid:0` alone), are those of `deploy/roles.json`, `{"principals":{"ts:park-kyungchan@github":["lead"],"uid:0":[...]}}`, the file the engine reads beside the store (`/var/lib/ontology-platform/ont/roles.json`, mode 0644): without it every claimed role is refused `role_not_admitted` (`roles_file_absent`) and every apply with no role `not_granted`.

A call of `ap deliver` installs a moving engine before running the roles step (`specs/ap/deliver.md` R42, R67, R58), so forward-only `roles.json` forms (such as `ts:` principals) wait until the new engine is installed and never brick an older engine; in that engine-move call the record's `roles` is `null` (R59). When the engine already names the tree id of `engine/` of the tip, `ap deliver` compares the blob `deploy/roles.json` of the tip with the host's file after the marker and before the schema and the pair (R58): equal bytes are `same`, a differing regular file is kept beside it as `roles.json.before-<12 hex>` and the tip's bytes are written (`written`), no blob at the tip is `absent`, and an entry that is not a regular file, or any failure, ends the call `roles_install_failed` (exit 4, `detail` `{"path"}`) with neither schema nor pair installed. The record's member `roles` is `{"before", "after", "result"}`. A change of the host's roles file by hand is put back only by the next merge's delivery (deliver.md R39, R58): the call that ends `current` does not look at it. No rollback of it is built: from the kept copy by hand (`install -m 0644 roles.json.before-<12 hex> roles.json` in that directory, read back by `sha256sum`).

Read the state of a delivery's roles step:

```sh
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["end"], r["code"], r.get("roles"))'
```

## The first delivery of roles

The `ap` installed before this merge sends no role and puts no roles file, and the schema of this merge refuses an apply with no role, so the first delivery is the Lead's, by hand, in this order:

1. Stop every timer of `deploy/` but `ont-backup.timer` (`systemctl stop ap-work.timer ap-deliver.timer ap-watch.timer ap-route.timer ap-clause.timer ap-resource.timer ap-quota.timer ap-status-page.timer ap-measure.timer ap-measure-sessions.timer ap-api-nightly.timer ap-api-weekly.timer`), and read that no service of them runs.
2. Install `deploy/roles.json` of the merge at `/var/lib/ontology-platform/ont/roles.json` (owner root, mode 0644: `git -C <clone> show <merge>:deploy/roles.json` into a temporary name of that directory, then `mv`), and read it back by `sha256sum` against the blob.
3. Run `ONT_ROLE=deliver ap deliver < /etc/agent-platform/deliver.json` twice back to back, as the delivery of the schema 21 did (deliver.md R42 to R44): the first call installs the engine of the tip (its record's `target` is `/usr/local/bin/ont`), the second, at once after it, the schema and the pair; its record names the pair at the merge, `schema` `{"from": 21, "to": 22, ...}` with `migrate` `ok` and `roles` `same`. The `ap` before the merge sends no role in its applies; the engine takes the role of the environment when the body has none (engine action.md R12), so `ONT_ROLE=deliver` makes the applies of the second call after the schema step (`start_install`, `close_install`) claim `deliver`, which the grant holds. If the second call ends `store_refused` with `not_granted` or `role_not_admitted`, read the record and put the file back (point 2) before the call is run again.
4. Start the timers stopped in point 1, and read `systemctl list-timers` and the next pass of each.

The undo: the schema is not lowered (deliver.md R40). A role refused for want of the file (`role_not_admitted`, `roles_file_absent`) comes back when the file is put back: point 2 again.

## An engine change

The engine is built, checked and delivered from `engine/` of the same commit as everything else (`specs/ap/deliver.md` R66 to R70, `specs/ap/check.md` R25, R26); it is the one rule, and no other file of a tree names an engine (a file of the retired pin that an older commit still holds is not read). The engine's identity is the Git tree id of `engine/` at the commit, which its `--version` prints as `ont <version> <id>` (`engine/crates/ont/build.rs`: `ONT_TREE_ID`, else Git at the top level when `engine/` is unmodified, else `unknown`). A merge that does not touch `engine/` keeps the id, so nothing is rebuilt.

Made: change `engine/` in the pull request that needs it, with the schema and `ap` when they follow; there is no pin to move. `engine/` is a protected tree (`specs/ap/unit-run.md` R36): a unit that changes it is of class `contract` or `effect`, since delivery installs its build as root.

Checked: `./check` reads the id (`git ls-tree HEAD -- engine`) and takes the engine in this order (`ci/engine.sh`): a file `<dir>/ont-<id>`; the `ont` on PATH, else `<dir>/ont`, when its `--version` names the id (so the host's delivered engine and the PC account's pushed engine serve every worktree without a build); else one build of `engine/` into `${CARGO_TARGET_DIR:-$PWD/target}/engine-tree/build`, after which `./check` also runs the engine's steps (`./check engine`: rustfmt, clippy and the tests of the workspace `engine/`, its trace of `engine/specs/ont/`, the test of its installer). A modified `engine/` is always built, prints `unknown`, and the build of `ap` stops `engine_differs` until the change is committed: commit, then run `./check` again. In CI each job restores the engine cached by the id (or builds it once) and puts it on PATH; the job `engine`, beside `lint` and `test`, runs `./check engine` when the change touches `engine/`. `ap check` keeps a call here (`pc_engine_differs`) only when `engine/` is unmodified, an engine installed on this host names its id and the PC's `ont` does not; every other call is placed by reachability, load and memory, and on the PC the fetch brings `engine/Cargo.lock`'s dependencies too and `./check` builds `engine/` in the worktree's target when the account's `ont` does not name the id (`specs/ap/check.md` R18, R19, R25).

Delivered: the first call after the merge finds the installed engine's id is not T's id of `engine/`, installs the engine from this repository's clone at T (`engine/scripts/install-ont.sh install <T>`: `git archive <T> engine`, built with `ONT_TREE_ID`, its `--version` read back; no second clone, no fetch, no ancestor test: the review that accepted T accepted its engine) and ends; the next call installs `ap` and `content/` of the same T. Two records:

```sh
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["target"], r["end"], r["to"], r["install"])'   # /usr/local/bin/ont installed <id> ..., then /usr/local/bin/ap installed <T> ...
git -C /var/lib/agent-platform/deliver/lifecycle-platform rev-parse <T>:engine                                                                   # <id>
ont --version                                                                                                                                 # ont <version> <id>
```

The engine attempt names this repository and the id as its `commit`. Rollback of the engine, with the timer stopped: `bash /var/lib/agent-platform/deliver/lifecycle-platform/engine/scripts/install-ont.sh rollback` (it restores the binary installed before, whichever rule installed it). A tree without `engine/` is refused `engine_missing`. The PC: delivery's push (R69) sends the host's engine once a local attempt installed it at the id; the user's own account runs `scripts/pc-pull.sh`, which builds `engine/` of the pulled commit (R70) and skips the build when its `ont` already names the id.

## The configuration files

With the member `etc` (`specs/ap/deliver.md` R53 to R57, R71 to R74) the host's configuration files follow a reviewed tree; today that is `/etc/agent-platform/policy.json`, the policy of models and accounts that `ap run` enforces. Its source is `host/etc/agent-platform/policy.json` of this repository: a change of the policy, and of the code that reads it, is one merged unit here, and the next run of the timer installs both. In each call that ends `current` or `installed` and is no rollback, after every other step and before the checkouts, delivery, when `etc` names this repository (`deploy/deliver.json`):

1. takes E, the tip T the call delivered, and F, the last tip a call of this kind recorded (`/var/lib/agent-platform/deliver/etc.tip`, written by every such call and kept by a call that refuses or rolls back); it makes no second clone, fetches nothing and judges nothing of its own (T's chain was judged for the pair);
2. checks its clone `/var/lib/agent-platform/deliver/lifecycle-platform` out at T when its `HEAD` is not T, and runs from it `bash host/scripts/install-etc.sh check <T>`, and unless that answered `same` for a T equal to F, `install <T>` and `check <T>` again. The installer reads `host/etc/agent-platform/policy.json` of T from the clone's objects (the clone has no remote), judges every main merge since its own record (`/var/lib/agent-platform/etc/installed`) by the reviews of this repository, runs `ap policy check` on the new bytes, and writes nothing when the host already holds them; else it keeps the replaced file under `/var/backups/agent-platform-etc/` and writes only its own target.

An `etc` that names another repository (the request before the host's configuration moved into `host/` named the former operations repository) is served as before: delivery

1. makes or reuses its clone `/var/lib/agent-platform/deliver/<name>` with the remote `origin` at `etc.url`, and fetches `main` (every call that reaches the step fetches that repository);
2. judges the merges from the clone's `HEAD` (F) up to the fetched tip (E) by the rule of the pair's chain: each a merge whose tree is its second parent's, with an accepting packet review of that head for that repository, and the report of the tip's review on disk with its digest; a new clone judges E alone; E equal to F judges nothing;
3. checks the clone out at E, and only then runs that repository's installer from it: `bash scripts/install-etc.sh check <E>`, and unless that answered `same` for an E already checked out, `install <E>` and `check <E>` again.

Delivery writes no configuration file itself, adds nothing to the installer's environment, passes no `--past` and never calls its `rollback`. The step changes no end, code or exit of the call.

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
- `differs`: the host's file is not at the tip; only `code` tells the states apart. `not_forward`: a hand edit of the host's file while the tip has not moved; `target_changed`: a hand edit when the tip has moved; in both the installer refuses to overwrite the file: compare the edit with the tip's file, then make the change a unit of `host/etc/` (of the operations repository, for an `etc` of that repository) or put the kept copy back. `verify_failed`: `ap policy check` refuses the tip's bytes, on every call until a merge repairs them. `not_accepted` as a code: the installer's own accepted check, which walks from its own record and also wants the review's pull request number to be the merge's.
- `not_accepted` as a code of this repository's installer, or `tree_differs`: a merge from the installer's record up to T cannot pass (`specs/ap/deliver.md` R74). The hand path, with the timer stopped: in delivery's clone at T, `cd /var/lib/agent-platform/deliver/lifecycle-platform && bash host/scripts/install-etc.sh install <T> --past <merge>:<reason>`, then `bash host/scripts/install-etc.sh check <T>` (exit 0); then start the timer, and the next call answers `same`.
- `not_accepted` as the result (an `etc` of another repository only): delivery's own judgement, with no program run and the clone's `HEAD` where it was; review the commit `detail` names. For a commit on the chain that cannot be reviewed, the hand path, with the timer stopped: run the installer by hand from a clean checkout of the operations repository at the tip, `bash scripts/install-etc.sh install <tip> --past <commit>:<reason>`, then remove delivery's clone of the operations repository (`rm -rf /var/lib/agent-platform/deliver/agent-vps-operations`), so that the next call judges the tip alone; then start the timer.
- `fetch_failed`: the clone could not be made, fetched, read or checked out; the next call tries again.
- `failed`: the first `check` refused or did not start (its code, `busy` for the installer's lock), the last `check` did not answer, or the store could not be read (`store_unreadable`); the next call tries again.

What the step leaves and what holds it back. `install` of `host/scripts/install-etc.sh` keeps a copy under `/var/backups/agent-platform-etc/` only when it writes; the operations repository's installer keeps one for every tip new to its clone, also when no byte under `etc/` changed; nothing prunes them. The step runs only after an end `current` or `installed`: a refusal of agent-platform's own delivery (`not_accepted`, `suppressed`, `held_by_rollback`, `pair_differs`, `build_busy`) holds the configuration back too; nothing is fetched then, so no `drift` finding of the configuration files opens, and the finding `end ...` of the detector `delivery` is the signal. A hand edit of the host's file is a `drift` finding of the watch within one pass (section "The watch").

Undo: remove only the member `etc` from the host's request, a copy kept and `ap deliver check` first; then the file `etc.tip` (and a clone of another repository) may be removed. The configuration files stay as the installer last wrote them.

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

With the policy's `hosts.pc` (a timer request) or the member `pc` (`specs/ap/deliver.md` R60 to R63), after every call that ends `current` or `installed` and is not a rollback, delivery pushes the host's installed `ont` binary over `tailscale ssh` to the PC checks account (`apcheck@ap-checks`) and, with the member `pc_stage`, the same bytes to the PC stage account (`apstage@ap-stages`, bin `/home/apstage/.cargo/bin/ont`, host `pc-stage`), and nowhere else on the PC: the SSH users are `apcheck` and `apstage`, and `ap` refuses any other (`root` included), recording one `install` object per target (on host `pc`, and on host `pc-stage` for `pc_stage`, each with its own attempts, limits and request ids) with digest and `--version` readback and automatic rollback to `.before-<12 hex>`. An offline PC ends the `pc` step `unreachable` and never changes the VPS call's `end`, `code` or exit.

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

The user let the local PC take `ap check` again (request `act-rq-8b0e561d`), and then, to use the PC as fully as possible, the verifier looks of `ap unit run` too (request `act-rq-af81bf13`, 2026-12-02). The hold `act-rq-447e57f0` on host `pc` stays until the delivery that installs this policy; the Lead lifts it after that delivery. Only a verifier look can run on the PC: `specs/ap/run.md` R57 admits `host` `pc` only for a Claude look of `role` `reviewer` and `ont_role` `verifier`, so no implementer, fixer, writer or page look runs there. So `host/etc/agent-platform/policy.json` keeps `hosts.pc` (`ssh`, `work` and `busy_load`) and holds the member `stages` inside it again:

```json
"stages": {
 "ssh": "apstage@ap-stages",
 "work": "/home/apstage/work/ap-stages"
}
```

The readers of `hosts.pc.stages`, none of them changed by this:

- `ap check` and its door (`specs/ap/check.md` R4, R16, R20) validate `stages` by R16 and otherwise ignore it: they place a check on the PC's checks account when the PC answers and is free, else here, as before.
- A look of `ap run` with `host` `pc` (`specs/ap/run.md` R57 to R59) probes the stage account `apstage@ap-stages` and runs on the PC under `/home/apstage/work/ap-stages`, or here with the reason its probe gives.
- A verifier round of `ap unit run` (`specs/ap/unit-run.md` R45) reads the store's `capacity` and asks for `host` `pc` when the PC can start a look and this host is loaded; else its look runs here.
- Delivery (`specs/ap/deliver.md` R60 to R63) works as before: it pushes `ont` to the PC checks account only, never to the stage account (section "The PC checks engine").

The compaction windows: by request `act-rq-69b5b2d2` the policy sets `writer.compact_window` and `reviews.compact_window` to 500000 tokens and `writer.compact_percent` and `reviews.compact_percent` to 90 (`specs/ap/unit-write.md` R2, `specs/ap/unit-review.md` R4, `specs/ap/run.md` R5), so the page writer and the review looks run with a window of 500,000 tokens and compact automatically at 90 percent of it: the CLI starts with `CLAUDE_CODE_AUTO_COMPACT_WINDOW` and `CLAUDE_AUTOCOMPACT_PCT_OVERRIDE` in the `env` of its settings (`specs/ap/run.md` R12). Two limits hold:

- A Claude look uses `reviews.compact_window` unless the look sets its own `reviewer.compact_window`, and `reviews.compact_percent` unless it sets `reviewer.compact_percent` (`specs/ap/unit-review.md` R4); the policy has no window by model. Both `fable` and `sonnet` are retired from interactive `models.allowed` / `reviews.models` (Anthropic Batch API IDs `claude-fable-5-2` and `claude-sonnet-5-5` remain only in `api.jobs` for `ap-batch-claude`). Note `ap gate merge` is retired (`specs/ap/merge.md#R16`).
- By request `act-rq-69b5b2d2`, the implementers, verifiers, fixers and settling stages of `ap unit run` on Claude take `units.compact_window` and `units.compact_percent` (500000 and 90; `specs/ap/unit-run.md` R3, R4); a stage on `agy` gets neither.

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
ap --version                                                         # names <from>, or its source key
git -C "$C" show '<from>:content/SHA256SUMS' > /tmp/deliver-sums && (cd /root/.agents && sha256sum -c --quiet /tmp/deliver-sums)
python3 -I - <<'PY'   # after the reads: a deploy state left at rollback_failed refuses every call (specs/ap/deliver.md R88)
import json, os
p = '/var/lib/agent-platform/deliver/deploy-state.json'
d = json.load(open(p))
if d['state'] == 'rollback_failed':
    d['state'] = 'rolled_back'   # the pair is back at from_commit
    with open(os.open(p + '.new', os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600), 'w') as f:
        json.dump(d, f)
    os.rename(p + '.new', p)
PY
```

The three commands a Lead runs by hand from the clone (`install-content.sh rollback`, `install-ap.sh rollback`, and for a null handle the forward install below) all run from one tree, the `commit` of the failed attempt, after the `git checkout` above. For a forward attempt that is the tree whose installers made the kept copies and whose `rollback-check` passed the tarball (`specs/ap/deliver.md` R18), the tree the command's own rollback of step 10 runs from (R29), and the store holds its accepting review (R25; `start_install` refuses a forward attempt without one); for a rollback attempt it is a commit that was installed before; and the forward install needs `HEAD` at the commit it installs (`scripts/install-content.sh` line 65). No command of this file runs a script from a tree at a commit that no attempt of the store names.

A recorded `rollback_content` holds the tree of `from` and is a tarball `scripts/install-content.sh rollback` takes back: the command checked the archive against the manifest of `from`, and asked `install-content.sh rollback-check` of it, before it recorded it (`crates/ap/README.md`, "Delivery"), and records none when no tarball does. When a handle is null, that part cannot go back to `<from>`: bring the pair forward to `<commit>` instead, from the same tree; the forward path never reads `origin/main` by hand. `scripts/install-ap.sh` installs only the commit the clone's `origin/main` names (lines 237 to 243) and `scripts/install-content.sh` tests that the commit is an ancestor of it (line 67): when `git -C "$C" rev-parse refs/remotes/origin/main` does not print `<commit>`, first `git -C "$C" update-ref refs/remotes/origin/main '<commit>'` (the walk does the same, `scripts/test-deliver.sh` line 236; the next call's fetch moves the ref forward again). Then `CARGO_TARGET_DIR=/var/lib/agent-platform/deliver/target bash "$C/scripts/install-ap.sh" install '<commit>'` and `bash "$C/scripts/install-content.sh" install '<commit>'`, and read the pair against `<commit>` as above. When the attempt is still `running` (an end `unrecorded`), close it by hand as `crates/ap/README.md` says. Then a Lead's install call (above), and `systemctl start ap-deliver.timer`.

## Undo

Disable the timer, and wait until a run that is going on has ended; the files stay in place (a Lead's install writes an absent unit file again and enables its timer). A run stopped while it waits for the build lock has started no attempt and leaves the pair and store unchanged; the next call needs no repair of that wait. Do not stop a run while it installs: a killed call leaves an attempt `running` that the next call has to settle.

```sh
systemctl disable --now ap-deliver.timer
systemctl is-active ap-deliver.service       # until it answers inactive or failed, not activating
```

The unit files, `/etc/agent-platform/deliver.json` and the state directory `/var/lib/agent-platform/deliver` (the clone, the build directory, `last.json`) stay. A merge that changes `ap-deliver.timer` while it is disabled leaves it disabled (`try-restart` starts nothing).

## The store's backup

`scripts/backup-store.sh` backs up the Ontology store with `ont backup` (a verified copy under the store's `backup/` directory; the engine keeps the newest three) and copies each new backup to an `rclone` remote, encrypted: the copy that goes to the remote is the backup encrypted with `gpg` to the public key of `recipient`, and the plain backup never leaves the host. `ont-backup.timer` starts `ont-backup.service` every hour (`Persistent=true`: a run missed while the host was off happens at the next boot). The service is a `Type=oneshot` in `agents.slice` that runs the installed script; `SuccessExitStatus` is not set, so a failed remote copy shows as a failed unit.

`ap deliver` installs `ont-backup.service` and `ont-backup.timer` and enables the timer (section "The unit files"). The script stays by hand. Before the install, one more hand step, the key: the decryption private key's home is Google Secret Manager secret `vps-store-backup-key-2026-12` in project `project-7a7ef156-6ea9-43dd-a46` (read by root's `gcloud`); the host keeps only the armored public key at `/etc/agent-platform/backup-recipient.asc` (OpenPGP fingerprint `D65227C97FD4CD808899A871F4D5746C67C55FDA`), and the private key is never persisted on disk outside an ephemeral `0700` directory under `/dev/shm` removed on every exit. Read the recipient back on the host: `gpg --show-keys --with-fingerprint /etc/agent-platform/backup-recipient.asc` lists one key that can encrypt (a `pub` line with fingerprint `D652 27C9 7FD4 CD80 8899  A871 F4D5 746C 67C5 5FDA` and an `[E]` subkey). Add `recipient` to `/etc/agent-platform/backup.json` before the new script is installed, else every run ends `recipient_missing` (exit 3; the local backup is still made). Then install the script, from a clean checkout of the merged commit, as root, before the timer's first run and again after a merge changes it:

```sh
install -d -m 0755 /usr/local/lib/agent-platform
install -m 0755 scripts/backup-store.sh /usr/local/lib/agent-platform/backup-store.sh
```

The settings are the JSON file `/etc/agent-platform/backup.json` (another path: the variable `AP_BACKUP_CONFIG`). A missing file means the defaults and no remote; an invalid file ends the run with exit 2 before anything is done. Members, all optional:

| Member | Meaning | Default |
| --- | --- | --- |
| `store` | the store's path (an absolute path) | `/var/lib/ontology-platform/ont/v2` |
| `state` | a directory (absolute) for the lock and `last.json` | `/var/lib/agent-platform/backup` |
| `remote` | an `rclone` path `name:dir/sub` (letters, digits, `_`, `.`, `-`, `/`; no `..`); absent or `""` means no remote. The `rclone` configuration of root names `name` | none |
| `keep` | how many files stay on the remote, 1 to 60 | 14 |
| `keep_daily` | besides those, the newest file of each of the newest `keep_daily` UTC days that hold one stays (per domain), 0 to 400 | 0 |
| `archive` | read by `scripts/restore-drill.sh` only: the directory of the store's archive (absolute), whose one row the drill reads back (section "Monthly restore drill"); `""` means none | `/var/lib/agent-platform/store-archive` when `store` is the default, else none |
| `recipient` | an absolute path (no control character) of a file that holds exactly one OpenPGP public key, binary or armored, as `gpg --recipient-file` takes it; needed for a remote, and a value that is not such a path is refused (exit 2) | none |

The root of `gdrive-lifecycle` is the folder `00-system` by its `root_folder_id`, a setting of the host's rclone configuration that no file of the repository holds; a rebuilt host makes it again before the first backup, else the backup and archive folders are written at the Drive root (design 10.7).

Each run writes `<state>/last.json` (`at`, `store`, `backup`, `sha256`, `bytes`, `retention_failure`, `remote`, `remote_name`, `recipient_sha256`, `deleted`, `code`) by a rename and prints one line `backup: <code or ok> <backup path or ->`. `sha256` and `bytes` are those of the plain local backup; `recipient_sha256` is the SHA-256 of the recipient file, null when the run did not read it. The exit is 0 (backup made, remote `copied`, `unchanged` or `none`; also `backup: busy` when a run holds the lock), 3 (backup made, a remote step failed: `code` is `recipient_missing` (a remote and no `recipient`), `encrypt_failed` (the recipient file is absent, empty or not a regular file, `gpg` is not on the path or fails, or its output is absent, empty or an SQLite file), `remote_copy_failed`, `remote_list_failed` or `remote_prune_failed`; the local backup stays) or 4 (`backup_failed`: nothing is copied or deleted). A run with a remote makes one `gpg` public-key encryption in a GnuPG home of its own under the state directory, so the GnuPG home of root is neither read nor written; no passphrase and no private key is involved. A backup is not copied again (`remote: unchanged`) only when the previous record is `copied` or `unchanged` with the same `sha256` and the same `recipient_sha256`: a record of the earlier script has no `recipient_sha256`, so the first run after the install, and the first run after a change of the key, copy even an unchanged store. The file on the remote is named `<YYYYMMDDTHHMMSSZ>-<12 hex of the digest of the plain backup>.sqlite.gpg`. The script deletes from the remote only names of that form and of the earlier plain form (`.sqlite`), oldest first, beyond `keep` of both together and the newest of each of the newest `keep_daily` days (by the `YYYYMMDD` of the name), so the plain copies the earlier script wrote leave once `keep` encrypted copies are newer; any other name stays. The output of `gpg`, like that of `rclone`, is discarded, so a journal line never holds credentials. The working files (the encrypted file and the `gpg` home, names that begin with `.`) are removed at the end of each run, and a run removes those a killed run left. Read the state:

```sh
systemctl list-timers ont-backup.timer
systemctl is-failed ont-backup.service       # failed: the last run exited 3 or 4
python3 -m json.tool /var/lib/agent-platform/backup/last.json
```

There is no automatic restore command; **authorized Lead restores only** (`content/runtime-references/ONTOLOGY-USE.md:75`). The decryption key lives in Google Secret Manager (`vps-store-backup-key-2026-12`, project `project-7a7ef156-6ea9-43dd-a46`, recipient `/etc/agent-platform/backup-recipient.asc`, fingerprint `D65227C97FD4CD808899A871F4D5746C67C55FDA`). The remote holds one encrypted series per domain (`<domain>-*.sqlite.gpg`, such as `work`, `academy_read`, and `academy_memory`); the manual procedure below restores the **`work` domain** (`/var/lib/ontology-platform/ont/v2/work.sqlite`) only and leaves other domains untouched. Key material stays inside an ephemeral `0700` directory under `/dev/shm` and is removed before restarting writers:

```sh
S=/var/lib/ontology-platform/ont/v2
W=$(umask 077 && mktemp -d /dev/shm/restore.XXXXXX) && mkdir -m 700 "$W/g"
F=$(rclone lsf gdrive-lifecycle:vps-store-backup-enc --include 'work-*.sqlite.gpg' | LC_ALL=C sort | tail -n 1) && rclone copyto "gdrive-lifecycle:vps-store-backup-enc/$F" "$W/f.gpg"
gcloud secrets versions access latest --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46 | GNUPGHOME="$W/g" gpg --batch --no-tty --quiet --import && GNUPGHOME="$W/g" gpg --batch --no-tty --quiet --output "$W/work.sqlite" --decrypt "$W/f.gpg"
sha256sum "$W/work.sqlite" && python3 -I -c "import sqlite3,sys; c=sqlite3.connect('file:'+sys.argv[1]+'?mode=ro',uri=True); print(c.execute('pragma integrity_check').fetchall(), [(t,c.execute(f'select count(*) from {t}').fetchone()[0]) for t in ('heads','history','action_log')])" "$W/work.sqlite"
# Confirm the SHA-256 prefix matches $F and integrity_check is [('ok',)] before replacing the live work domain:
systemctl stop ont-serve.service ap-bypass-audit.timer ap-credit-feed.timer ap-dashboard-feed.timer ap-deliver.timer ap-disk-auto-prune.timer ap-disk-series.timer ap-load-series.timer ap-local-hygiene.timer ap-measure-sessions.timer ap-merge.timer ap-orchestrate.timer ap-pg-archive-fn-calls.timer ap-pg-dump-hot.timer ap-pg-dump.timer ap-quota-feed.timer ap-record-triage.timer ap-restore-drill.timer ap-size-report.timer ap-storage-check.timer ap-store-archive.timer ap-watch-settings.timer ap-watch.timer ap-work.timer ont-backup-academy.timer ont-backup.timer
systemctl is-active ont-serve.service ap-bypass-audit.service ap-credit-feed.service ap-dashboard-feed.service ap-deliver.service ap-disk-auto-prune.service ap-disk-series.service ap-load-series.service ap-local-hygiene.service ap-measure-sessions.service ap-merge.service ap-orchestrate.service ap-pg-archive-fn-calls.service ap-pg-dump-hot.service ap-pg-dump.service ap-quota-feed.service ap-record-triage.service ap-restore-drill.service ap-size-report.service ap-storage-check.service ap-store-archive.service ap-watch-settings.service ap-watch.service ap-work.service ont-backup-academy.service ont-backup.service   # wait until none is active/activating
TS=$(date -u +%Y%m%dT%H%M%SZ) && mv -- "$S/work.sqlite" "$S/work.sqlite.pre-restore.$TS"
for ext in -wal -shm; do if [ -e "$S/work.sqlite$ext" ]; then mv -- "$S/work.sqlite$ext" "$S/work.sqlite.pre-restore.$TS$ext"; fi; done
install -m 0600 -o root -g root "$W/work.sqlite" "$S/work.sqlite"
GNUPGHOME="$W/g" gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf -- "$W"
printf '{}' | ont --store "$S" describe
systemctl start ont-serve.service ap-bypass-audit.timer ap-credit-feed.timer ap-dashboard-feed.timer ap-deliver.timer ap-disk-auto-prune.timer ap-disk-series.timer ap-load-series.timer ap-local-hygiene.timer ap-measure-sessions.timer ap-merge.timer ap-orchestrate.timer ap-pg-archive-fn-calls.timer ap-pg-dump-hot.timer ap-pg-dump.timer ap-quota-feed.timer ap-record-triage.timer ap-restore-drill.timer ap-size-report.timer ap-storage-check.timer ap-store-archive.timer ap-watch-settings.timer ap-watch.timer ap-work.timer ont-backup-academy.timer ont-backup.timer
```

Before swapping the live file, confirm that the SHA-256 of `$W/work.sqlite` begins with the 12 hex digits of `$F`, `PRAGMA integrity_check` answers `[('ok',)]`, and no `deploy/` timer service, transient `ap-unit-*` run, or interactive `ap`/`ont` session is active. Moving `$S/work.sqlite` together with any `$S/work.sqlite-wal` and `$S/work.sqlite-shm` sidecars to `$S/work.sqlite.pre-restore.$TS{,-wal,-shm}` preserves committed WAL transactions in the kept-aside copy while clearing the live WAL path so leftover frames cannot replay onto the restored `0600` `root:root` database; read back with `ont --store "$S" describe` before restarting `ont-serve.service` and the `deploy/` timers. What is not offered: the encryption keeps what the remote holds from being read, but the credential that writes the remote can also delete its files, so a root process of the host can delete the copies; a remote with a credential that writes without delete, or a retention rule of its own, is a choice the user makes separately.

Undo: disable the timer and wait until a run that is going on has ended; the unit files stay in place.

```sh
systemctl disable --now ont-backup.timer
systemctl is-active ont-backup.service       # until it answers inactive or failed, not activating
```

The script, `/etc/agent-platform/backup.json`, the public key file, the state directory and the files already on the remote stay; remove the last three by hand when no run will happen again.

### Academy store backup (`ont-backup-academy`) and stale `ont/v2` retirement

`ont-backup-academy.timer` and `ont-backup-academy.service` back up the isolated Academy SQLite store (`/var/lib/ontology-platform/academy`) hourly using `/usr/local/lib/agent-platform/backup-store.sh` with `AP_BACKUP_CONFIG=/etc/agent-platform/backup-academy.json` (sourced from `host/etc/agent-platform/backup-academy.json`, public key path only, no secrets; `scripts/ap-academy-backup` is the manual wrapper; `ont-backup-academy.service` is guarded by `ConditionPathExists=/etc/agent-platform/backup-academy.json` and `backup-store.sh` refuses any missing non-default `AP_BACKUP_CONFIG` with exit 2 so it never falls back to `ont/v2`). For `academy*` domains, both `ont backup` (local retention) and `backup-store.sh` (remote pruning) gate pruning on real OS `SystemTime::now() >= 1797836220` (`2026-12-21T06:57:00Z`), verify Tier-1 integrity (`ont_sql::verify_copy` + `PRAGMA integrity_check == "ok"` + `ONT_ROLE=academy ont --sql-store <dir> describe == ok`), and close the same-digest skip whenever `--verify-restore` is passed. Stale `academy_{memory,read}.sqlite*` retirement under `/var/lib/ontology-platform/ont/v2` runs post-gate through `scripts/ap-academy-retire-v2` (`ont backup retire-stale-v2 --tier2-dir <DIR>`).

## Monthly restore drill

`scripts/restore-drill.sh` exercises the remote restore path once a month without touching the live store: it reads `remote` and `store` from `/etc/agent-platform/backup.json` (`AP_BACKUP_CONFIG`), sweeps any stale `ap-restore-drill.*` directories under `AP_DRILL_SHM_BASE` (default `/dev/shm`) left by a prior killed run, downloads the newest `work-*.sqlite.gpg` into an ephemeral `0700` directory under that base, imports the decryption key from Google Secret Manager (`vps-store-backup-key-2026-12`, project `project-7a7ef156-6ea9-43dd-a46`) into a `0700` `GNUPGHOME` inside that directory, decrypts, verifies the 12-hex SHA-256 prefix against the remote filename, runs `PRAGMA integrity_check` and row counts of `heads`, `history` and `action_log` read-only, compares the digest and counts with the newest local plain backup under `<store>/backup/` when one exists, reads one archived row back with `ap-store-archive --read` when the store's archive directory (the member `archive`, section "The store's retention") holds a row and fails the drill (`archive_read_failed`) when it cannot, kills `gpg-agent` and removes the ephemeral directory (on normal exit, signals, and via `ExecStopPost` on `/dev/shm/ap-restore-drill.*` even after `SIGKILL` or OOM), and records one `eval_run` (`suite: backup-restore-drill`, `effort: deterministic`) through `ont action apply` under `ONT_ROLE=measure` (`record_eval_run`). On any drill or recording failure it exits non-zero so `ap watch`'s `services` detector opens `failed ap-restore-drill.service` (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`). `ap-restore-drill.timer` runs on the first of each month at `04:00:00 UTC` (`Persistent=true`, `RandomizedDelaySec=1h`); `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50).

```sh
systemctl is-enabled ap-restore-drill.timer
systemctl is-failed ap-restore-drill.service
printf '{"view":"eval_runs","args":{}}' | ont render
```

Undo: `systemctl disable --now ap-restore-drill.timer`; the unit files stay.

## PostgreSQL (ap-pg)

`ap-pg.service` runs the host's PostgreSQL 17 with pgvector in one container `ap-pg` (runbook `docs/runbooks/ap-pg.md`): port 5432 on `127.0.0.1` only, 1.5 GiB memory (`--memory 1536m --memory-swap 1536m`), `--oom-score-adj -500`, one CPU, `shared_buffers=384MB`, `maintenance_work_mem=256MB`, data in `/var/lib/agent-platform/pg/data`. `scripts/ap-pg prepare` makes `/var/lib/agent-platform/pg` (0700) and, once, `secrets.json` (0600, root), the only file holding the passwords of `postgres`, `corpus_writer` and `corpus_reader`; `scripts/ap-pg roles` applies them as SCRAM verifiers on psql's stdin, creates the database `corpus` and extension `vector`, and grants `corpus_reader` read on `public`'s tables now and later. `roles` also creates `ont_engine` (`LOGIN`, no password, `NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION NOBYPASSRLS`, `CONNECT` and `CREATE` on `corpus`), writes the data directory's `pg_hba.conf` as `local all postgres peer`, `local all ont_engine peer map=ont`, `host all all all scram-sha-256` and `pg_ident.conf` as `ont root ont_engine` (each 0600, by rename; the first `pg_hba.conf` it replaces stays as `pg_hba.conf.before-<UTC stamp>`), reloads, and fails `hba_unreadable` unless `pg_hba_file_rules` reads back those 3 rules with no error and no `trust` row. The engine reaches the server on the socket `/run/ap-pg/socket/.s.PGSQL.5432` (`prepare` makes `/run/ap-pg/socket` 0700, mounted as the container's `/var/run/postgresql`) as `ont_engine` by peer, mapped from the host's `root`; TCP stays `127.0.0.1:5432` with SCRAM-SHA-256. Its first user is lifecycle-corpus's `tools/release_pg.py --container ap-pg` (import and reconcile of the served release as the container's `postgres`). `ap-pg-dump.timer` starts `ap-pg-dump.service` daily at `03:40:00 UTC` (`Persistent=true`). `ap deliver` installs all three and enables `ap-pg.service` and the timer (`specs/ap/deliver.md` R48 to R50); its health gate runs `scripts/ap-pg probe` (`crates/ap/src/deliver_apollo.rs`), which also reports container cgroup v2 `memory` (`current_bytes`, `anon_bytes`, `file_bytes`, `shmem_bytes`, `limit_bytes`, or `null` when absent) and `socket` (true when `SELECT 1` answers as `ont_engine` through the socket; not part of `ok`). No work, Academy or other store data goes into it.

```sh
systemctl is-active ap-pg.service
python3 -I -B scripts/ap-pg probe          # {"ok":true,"version":"17.12","vector":"…","listen":["127.0.0.1:5432"],"memory":{…},"socket":true}
ss -ltn | grep ':5432 '                    # 127.0.0.1:5432 alone
```

Undo: `scripts/ap-pg undo` stops and disables all 5 units (`ap-pg.service`, `ap-pg-dump.service`, `ap-pg-dump.timer`, `ap-pg-dump-hot.service`, `ap-pg-dump-hot.timer`) and removes the container; `/var/lib/agent-platform/pg` (data, dumps, secrets) stays unless `--remove-data --confirm`. The unit files stay; the next delivery finds them `same` and enables nothing. Undo of the socket's login alone, with the server running: copy the kept `pg_hba.conf.before-<stamp>` over `pg_hba.conf` and run `SELECT pg_reload_conf()` (`docker exec --user postgres ap-pg psql -U postgres -c 'SELECT pg_reload_conf()'`); it holds until the next start of `ap-pg.service`, whose `roles` writes the lines again unless this change's `scripts/ap-pg` is reverted first (runbook section "The engine's socket").

## The work store's rehearsal

`scripts/ap-store-rehearse [--backup <file>] [--runs 5] [--keep]` (Python 3, standard library; test
`ci/test_ap_store_rehearse.py`) rehearses the cutover of the work domain to `ap-pg` on scratch copies and measures it;
no timer or unit runs it, and it touches no live store. Its source is the newest hourly backup
`/var/lib/ontology-platform/ont/v2/backup/work-<UTC>.sqlite` (or `--backup`), read only by a copy into a `mktemp -d`
scratch directory (then `chmod 0400`); a path under `/var/lib/ontology-platform/ont/v2` that is not under `backup/` is
refused with exit 2 before any read. It creates `rehearse_<UTC stamp>` with `scripts/ap-pg scratch-create`, and every
`ont-pg-corpus` call connects on `/run/ap-pg/socket` as `ont_engine` (peer, no password) with `--io-timeout-ms 600000`.
Steps, each one JSON line with its `ms`: `source`; `create`; `install` (`ont-pg-corpus install-ddl`, the work schema's
DDL into the empty schema `work_install`); `copy` and `verify` (`ont-pg-corpus sync-and-bench --domain work --runs 1`:
the six tables, then rows, count and SHA-256 of each type's heads, highest keys and the history's SHA-256 equal);
`export` (`ont-pg-corpus export`: back to a new SQLite file at one REPEATABLE READ snapshot, verified equal); `dump` and
`restore` (`pg_dump -Fc`, `pg_restore` into `rehearse_<stamp>_restore`, then an export of it verified equal); then, per
command, `--runs` runs on a SQLite scratch copy and as many on a scratch directory whose `backend.json` names the
scratch database: `ap status --sql-brief`, one `ap work` pass under a scratch policy that admits no start (units
directory under the scratch directory, `work.pages` 0, no `repositories`, a quota floor of 6400; `systemd-run` on
`PATH` a stub that records and exits 1, `systemctl` one that passes only reading verbs: a start, a recorded call or an
answer that is not a pass fails the rehearsal), one `ont action apply` of `record_check_run` and one `ont search` of
units. `cleanup` drops both databases and removes the scratch directory (`--keep` keeps the directory), also on
failure. The last line is `{"ok","steps","gate":[{"command","sqlite_ms","pg_ms","limit_ms","pass"}],"load_1m"}`, each
time a median, the limit `max(1.5 x SQLite median, SQLite median + 15 ms)`; exit 0 when every step and gate holds, 1
when a gate fails, 2 on usage or a failed step.

Run once as root, with the merged `ap`, `ont` and `ont-pg-corpus` installed and nothing else in flight:

```sh
cat /proc/loadavg                                   # the first field at most 3
nice -n 10 python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-store-rehearse --runs 5 | tee "$(mktemp)"
docker exec --user postgres ap-pg psql -U postgres -At -c "SELECT datname FROM pg_database WHERE datname LIKE 'rehearse%'"   # none
```

## Daily disk series

`scripts/ap-disk-series` records a daily disk usage time series so growth rates are directly observable across `/` and the twelve default roots (`/root/workspace`, `/root/.claude`, `/var/lib/agent-platform`, `/var/lib/ontology-platform`, `/tmp`, `/root/.cache`, `/root/.local`, `/root/.agy-accounts`, `/root/.bun`, `/opt`, `/var/log`, `/var/cache`; none lies inside another, and all lie on the file system of `/`). Each run measures `/` (`size_bytes`, `used_bytes`, `free_bytes` via `df -B1`) and each existing root plus its immediate subdirectories using `du -x -B1 --max-depth=1` bounded with `nice -n 19`, `ionice -c 3` and `timeout`, appending one compact JSON line (`at`, `fs`, `top_dirs` holding the five largest immediate subdirectories across the roots, `roots` holding each root's `status`, `bytes`, and per-root `top_dirs` of its five largest immediate subdirectories, `measurement_failed`) to `/var/lib/agent-platform/measure/disk.jsonl`. The `du` of one root is bound by the smaller of `--timeout` (default 900 seconds) and what is left of `--total-timeout` (default 3000 seconds, whole seconds, rounded down); when less than one second is left, each existing root not yet measured records `status: "timeout"` without a `du`, the line is still written, and the exit is 1, so the roots never take longer than the total and the line is written before the unit's `TimeoutStartSec`. Absent roots record `status: "absent"`, total 0 and empty `top_dirs` without failing, even after the total ran out; a `df` failure or a `du` timeout/error records the cause in `measurement_failed` and exits 1 so `ap watch`'s `services` detector reports `failed ap-disk-series.service` (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`). `ap-disk-series.timer` starts `ap-disk-series.service` daily at `03:30:00 UTC` (`Persistent=true`); `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50).

```sh
systemctl is-enabled ap-disk-series.timer
tail -n 1 /var/lib/agent-platform/measure/disk.jsonl | python3 -m json.tool
```

Undo: `systemctl disable --now ap-disk-series.timer`; the unit files and `/var/lib/agent-platform/measure/disk.jsonl` stay.

## Minute load series

`scripts/ap-load-series` (`specs/ap/measure.md` R28, test `ci/test_load_series.py`) records this host's one-minute load and `agents.slice` memory once a minute, so that a criterion on the host's load or slice memory is read from a record and not from one look at `uptime`. Each run appends one compact JSON line of five members `{"at", "load1", "cpus", "agents_slice", "tailnet"}` to `/var/lib/agent-platform/measure/load.jsonl`: `at` the UTC time to the second, `load1` the one-minute load average (`/proc/loadavg`, two decimals), `cpus` the host's CPU count, and `agents_slice` (`{"current_bytes", "anon_bytes", "file_bytes", "high_events", and optional "kernel_bytes"}` read from `--slice-cgroup`, default `/sys/fs/cgroup/agents.slice`, via `memory.current`, `memory.stat` (`anon`, `file`, optional `kernel`) and `memory.events` (`high`), or `null` when that directory does not exist), and `tailnet` the established TCP sockets on this host's tailnet address by peer and port (`opened_by`, `bytes_in`, `bytes_out`, `sockets`, `new`), or `null` when a command fails. It uses the Python standard library only and calls two commands, `tailscale status --json` (peer host names) and `ss` (`ss -tlnH`, `ss -tinH`); it reads nothing else but the load, the CPU count and the optional slice cgroup files, and writes two files: `load.jsonl`, created owner-only (`0600`) when absent, each line appended under the file's lock, and the owner-only state file `.load.jsonl.tailnet-state.json` beside it, the sockets of the previous minute that `new` counts against. The series is read by a Lead, by `scripts/ap-size-report` and by `ap watch`'s `host` (`specs/ap/watch.md` R53). Retention: when the oldest line is more than 31 days old, the run writes the lines of the last 30 days to a new owner-only file beside it and renames that over the old one, so the file is rewritten at most once a day and holds 30 to 31 days (about 45,000 lines, under 6 MB). An output that cannot be written, an existing `--slice-cgroup` directory whose required files or keys cannot be read or parsed, or a rewrite that fails, is one line `error: ...` on standard error and exit 1, which `ap watch`'s `services` detector reports as `failed ap-load-series.service`. `ap-load-series.timer` starts `ap-load-series.service` at second 0 of every minute, in `agents.slice` with `Nice=19` as `ap-disk-series.service`; it has no `Persistent=`, since a missed minute has no load to record later. `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50); there is no hand step.

```sh
systemctl list-timers ap-load-series.timer
tail -n 3 /var/lib/agent-platform/measure/load.jsonl
# the share of the last hour's minutes with load1 at or under 1.8
python3 -I -c 'import json,sys,datetime as d; c=(d.datetime.now(d.timezone.utc)-d.timedelta(hours=1)).strftime("%Y-%m-%dT%H:%M:%SZ"); r=[json.loads(l) for l in open(sys.argv[1]) if l.startswith("{")]; r=[x for x in r if x["at"]>=c]; print(len(r), sum(x["load1"]<=1.8 for x in r)/len(r) if r else None)' /var/lib/agent-platform/measure/load.jsonl
```

Undo: `systemctl disable --now ap-load-series.timer`; the unit files and `/var/lib/agent-platform/measure/load.jsonl` stay.

## Daily size report

`scripts/ap-size-report` (`specs/ap/measure.md` R30, test `ci/test_size_report.py`) runs daily to measure ontology store growth, function latency, and `agents.slice` memory ceilings without modifying any store or cgroup limit. It opens every `*.sqlite` domain file in `--store-dir` (default `/var/lib/ontology-platform/ont/v2`) strictly read-only (`mode=ro`), reads `--load-series` (default `/var/lib/agent-platform/measure/load.jsonl`) over the trailing `--window-days` window (default `3`), and appends one compact JSON line (mode `0600`, exclusive lock, fsync, 30/31-day retention) to `/var/lib/agent-platform/measure/size-report.jsonl` holding: `at`, `work_backend`, `domains` (`live_heads_by_type`, `table_bytes`, `fn_p95_ms`, `partition_triggers` for tables > 5 GiB, and `typed_column_triggers` when `work_backend != "sqlite"` and live heads > 100,000 or function p95 > 100 ms), and `agents_slice` (3-day p99 of anonymous+kernel memory, anon, file, `max_high_events`, `high_events_delta`, and `recommended_slice_ceiling_bytes` = `min(p99 + 512 MiB, 5 GiB)` so with `ap-pg`'s 1.5 GiB total never exceeds 6.5 GiB). `ap-size-report.timer` starts `ap-size-report.service` daily at `03:50:00 UTC` (`Persistent=true`); `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50).

```sh
systemctl is-enabled ap-size-report.timer
systemctl start ap-size-report.service
tail -n 1 /var/lib/agent-platform/measure/size-report.jsonl | python3 -m json.tool
```

Undo: `systemctl disable --now ap-size-report.timer`; the unit files and `/var/lib/agent-platform/measure/size-report.jsonl` stay.

## The archive of session records

`scripts/ap-archive` (contract `specs/ap/archive.md`, test `scripts/test-ap-archive.sh`) moves whole old session records (`session-records`, 14 days) and closed task directories (`task-dirs`, 7 days, R40) off this host as one encrypted archive on the remote, and removes stale rebuildable build directories (`target`, `node_modules`, `.venv`, 3 days, R41) without archiving. `deploy/ap-disk-series.service` carries a non-destructive `ExecStartPost=-` hook (`scripts/ap-disk-archive-hook`, under `IOSchedulingClass=idle`, `Nice=19`, `CPUQuota=15%`) that runs `upload --verify` on any `uploaded` record, skips `plan` and `upload` for any class that already has an `uploaded`, `verified` or `restorable` record (avoiding duplicate daily uploads while local files await owner-word prune), runs ciphertext `upload` to `gdrive-lifecycle:` only when `/` free `< 30 GiB` or reclaimable bytes `>= 1 GiB`, sends `SIGTERM` before `SIGKILL` on timeout so `/dev/shm` GnuPG homes are cleaned, and continues to the next class; transient Drive/rclone failures are ignored by the `-` prefix so `ap-disk-series` never breaks, and the hook **never** calls `prune`, `prune-rebuildable` or `close`. Verbs: `plan <class>`, `plan-rebuildable`, `upload <class>`, `upload --verify <id>`, `check-restore <id> --key-file <path>`, `restore <id> --into <dir> --key-file <path>`, `prune <id> --owner-word <key> --client <name> --agent <name> --session <id>`, `prune-rebuildable <id> --owner-word <key> --client <name> --agent <name> --session <id>` and `close <id> --client <name> --agent <name> --session <id>`. Only `prune` and `prune-rebuildable` delete, and only local files; nothing of this tool deletes on the remote. The roots for `session-records` are `/root/.claude` and each `/root/.claude/homes/<home>`, or `AP_ARCHIVE_ROOTS` (joined by `:`). The root for `task-dirs` and `rebuildable` is `/root/workspace/work`, or `AP_ARCHIVE_WORK`. `prune-rebuildable` takes an exclusive non-blocking `flock` on an existing `AP_BUILD_LOCK` (default `/var/lib/agent-platform/build.lock`; never created by `ap-archive`, refusing `build_lock_unavailable` if missing) for its whole run.

- Settings: `recipient` and the name of `remote` (the text before its first colon) of `/etc/agent-platform/backup.json` (`AP_BACKUP_CONFIG`), the same public key as the store's backup; the archives go to `<remote name>:vps-session-records-enc/<id>.tar.zst.gpg` (`session-records`) and `<remote name>:vps-task-dirs-enc/<id>.tar.zst.gpg` (`task-dirs`). A remote directory that does not exist yet lists as empty (rclone's exit 3), and the first `rclone rcat` makes it.
- State: `/var/lib/agent-platform/archive` (`AP_ARCHIVE_STATE`, mode 0700, owned by `root`) holds `lock` (exact preserved filename), `log.jsonl` (one line a change of state; the last line of an id is its record), `<id>.manifest.gz`, plus `scripts/ap-disk-archive-hook`'s `hook.lock` (mode 0600, cycle-wide non-blocking serialization) and `hook-last.json` (mode 0644, metadata-only schema v1). The GnuPG home of a run is a 0700 directory under `/dev/shm`, removed when the run ends. Wave 14 extends `ontology/work.schema.json` additively to `work@58` (`11` `archive_class_kind` values: 2 prunable + 8 upload-only including `ont-v2-frozen` and `pg-hot-dumps-old` + `rebuildable`). Both new classes are strictly `upload_only: True` (`0 B` autonomous local deletion). `ap deliver` installs `work@58` schema (`crates/ap/src/deliver.rs:5673`) strictly before deploying scripts (`5712`). **Rollback rule:** NEVER `git revert` `ontology/work.schema.json` back to `57` (`crates/ap/src/deliver.rs:1257-1262` refuses lower schema versions with `schema_differs`); rollback MUST be a forward scripts-only revert keeping schema `work@58` (all 9 original enum values remain valid).
- Lock hierarchy & `ap-pg` coordination: `hook.lock` (hook only) is outside `ap-archive`/`ap-pg`. Inside `ap-archive`, `AP_ARCHIVE_STATE/lock` (Level 1) is always acquired before `.dump-daily.lock` or `.dump-hot.lock` (Level 2). `ap-pg dump` holds `.dump-daily.lock`; `ap-pg dump-hot` holds `.dump-hot.lock` (separate locks so daily dumps never block 15-minute hot dumps). `ap-archive upload pg-dumps-old` opens selected dump FDs under `.dump-daily.lock` (`PG_DUMP_LOCK_MAX_HOLD_SECONDS=240s`); `ap-archive upload pg-hot-dumps-old` probes `.dump-hot.lock` read-only in `plan` (never `O_CREAT`) and opens selected dump FDs under `.dump-hot.lock` (`PG_HOT_DUMP_LOCK_MAX_HOLD_SECONDS=5.0s`), releasing the lock before network streaming. Pre-existing `ap-pg` retention constants (`KEEP=3`, `KEEP_RECENT=8`, `KEEP_HOURLY=24`, `KEEP_DAILY=3`) remain unchanged.
- Read-only owner-approval inventory: `scripts/ap-storage-audit --json` performs zero tool-initiated content/index/lock writes and zero deletions (`autonomous_reclamation_bytes: 0`). Output contains local task-dir paths and validated Docker volume names for owner review — never commit or publish audit output.
- `plan` reads the roots alone (and the store for `task-dirs`) and prints `class`, `cutoff`, `sessions`, `files`, `bytes`, `links_skipped` (plus `unresolved_holds` for `task-dirs`). `plan-rebuildable` takes the state lock, checks open intents, active holds, `/proc/*/cwd`, `/proc/*/fd` and Git-ignore status (outside Git or ignored with zero tracked files, outside `edu-lessons`, `>3d` untouched), and when non-empty writes `<id>.manifest.gz` and a `planned` record. `upload` lists the remote, marks `abandoned` a record an earlier run left `uploading`, reads every selected file once into the manifest, streams `tar | zstd | gpg --encrypt | rclone rcat` (nothing staged on the host; `ExactHashingReader` enforces exact byte/SHA-256 parity and post-stream identity verification before writing `stable_stream: true` strictly to `log.jsonl`) and ends `verified` when the listing holds exactly one object of the name with the MD5 and byte count it sent. `upload --reconcile-only <class>` runs deterministic R11 reconciliation (`uploading -> abandoned`, never deleting remote objects) under `AP_ARCHIVE_STATE/lock`. `store_record_failed` surfaces store recording failures explicitly. `check-restore` reads the object back through `gpg --decrypt` with the key file given and ends `restorable` when every member's name, size and SHA-256 equals the manifest.
- `restore` reads the object of a record (`verified` or later) back into an existing empty directory, every file at its path with its SHA-256 compared, and changes no state; a member with an absolute path, a `..` component, a link or a special file is `member_unsafe`.
- `prune` takes a `restorable` record and the owner's word (`ont search` then `ont get` of `owner_word`: granted, act class `deletion`, target exactly `ap-archive:<class>:<id>`), validates the word's use once in the store, then deletes the manifest's files, a session or task directory whole or not at all: a group any file of which changed in size or mtime or is held open by a process (`/proc/*/fd`) keeps every file (`kept_changed`, `kept_open`, `kept_with_session`), and each file is tested again directly before its delete. `prune-rebuildable` applies the same owner-word, manifest, open-file, hold/intent and `O_NOFOLLOW` rules to a `planned` `rebuildable` record (`target` `ap-archive:rebuildable:<id>`) while holding `AP_BUILD_LOCK`. Both write `pruned` with the counts and `bytes_freed`, apply `use_owner_word` once (claim `role` `lead`, the `--agent` and `--session` given, request id `<id>-use-word`, without `ONT_ROLE`) and end `closed`. A prune cut after `pruned` is finished by `close` with the same `--client` and `--agent`.
- Exits: 0 done; 2 refused before any effect (`usage`, `unknown_class`, `busy`, `recipient_missing`, `remote_missing`, `unknown_record`, `record_not_uploaded`, `record_not_verified`, `into_not_empty`, `record_not_restorable`, `record_not_planned`, `work_root_differs`, `holds_unresolved`, `store_unqualified`, `proc_unreadable`, `build_busy`, `build_lock_unavailable`, `word_missing`, `word_not_granted`, `word_other_act`, `word_other_target`, a code the store answers such as `not_granted`, `store_unreadable`, `record_not_pruned`, `close_other_actor`); 3 a step failed after an effect (`remote_failed`, `stream_failed`, `readback_mismatch`, `restore_mismatch`, `member_unsafe`, `delete_failed`, `word_use_refused`, or a mid-prune guard failure after unlink/rmdir). The error is one line `{"error":{"code":"<code>"}}` on standard error.

The first use (a trial root first, then the class's default roots); the key file is the store backup's decryption key, fetched into a 0700 directory under `/dev/shm` as in "The store's backup" and removed after:

```sh
python3 -I scripts/ap-archive plan session-records
AP_ARCHIVE_ROOTS=<trial root> python3 -I scripts/ap-archive upload session-records   # ends "state":"verified"
python3 -I scripts/ap-archive check-restore <id> --key-file "$W/key.asc"                # ends "state":"restorable"
tail -n 1 /var/lib/agent-platform/archive/log.jsonl | python3 -m json.tool
```

A record left `uploaded` (a listing that did not yet show the object) is verified again by `upload --verify <id>`. Undo: none is needed for these steps; they delete nothing, and an object on the remote stays until the Lead names it.

The prune of a `restorable` record, after the owner's word naming `ap-archive:session-records:<id>` (act class `deletion`) is granted in the store; the Lead reads the free space before and after:

```sh
df -B1 /
python3 -I scripts/ap-archive prune <id> --owner-word <word key> --client ap-archive --agent <agent> --session <session>   # ends "state":"closed"
df -B1 /
```

The line names `deleted`, `kept_changed`, `kept_open`, `kept_with_session`, `already_absent` and `bytes_freed`, and the owner word reads `used`. A run that ended `pruned` (exit 3 `word_use_refused`, or a cut run) is finished by `close <id>` with the same `--client` and `--agent`. Undo: the files come back by `restore <id> --into <empty dir> --key-file <path>` and a copy from there to their paths; the deletion itself is not undone.

## The store's retention

`scripts/ap-store-archive` keeps `work.sqlite` bounded (ADR-001 section 5): `fn_calls` rows older than 7 days and `history`, `action_log` and `action_edits` rows older than 30 days are written, from one read snapshot, to `<domain>-archive-<YYYYMMDDTHHMMSSZ>.{history,action_log,action_edits,fn_calls}.jsonl.gz` with a `.sha256` and a `.manifest.json` (row count and key range of each file); every file is read back from disk (decompression, line count and keys equal to the rows selected, SHA-256 equal to the manifest) before a row is deleted, and a failed verification deletes nothing (exit 4). Never selected: `heads`, a `history` row a head references or a kept action edited, and, for each `answer_sha256` that a kept `fn_calls` row with `answer` NULL carries, the newest row of that digest whose `answer` is not NULL and the newest such row before the kept row, so every kept deduplicated row still resolves its text in the store. Deletes go in transactions of at most 500 rows (`BEGIN IMMEDIATE`, busy timeout 5 s, a pause between batches so the engine's writers, whose own busy timeout is 10 s, get in); a batch still busy after three attempts stops the run `store_busy` (exit 5), the rows of the earlier batches deleted and the rest left for the next run. No `VACUUM` unless `--vacuum` (freed pages are reused; `--prune` alone no longer vacuums). `PRAGMA foreign_key_check` is read after the prune. This is the named exception to `ont` as the store's only writer that ADR-001 section 5 allows.

`ap-store-archive.timer` starts `ap-store-archive.service` daily at `04:10:00 UTC` (`Persistent=true`) on `/var/lib/ontology-platform/ont/v2/work.sqlite` into `/var/lib/agent-platform/store-archive`; `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50). With `--backup-config /etc/agent-platform/backup.json` each archive file the remote lacks is encrypted with `gpg` to `recipient` and copied to `<remote>/store-archive/<name>.gpg`, as `scripts/backup-store.sh` copies a backup (no remote: nothing leaves; `recipient_missing`, `encrypt_failed`, `remote_copy_failed` or `remote_list_failed`: exit 3, the local files stay and the next run copies them); the output of `gpg` and `rclone` is discarded. A run in the archive directory's lock answers `busy` and exits 0. Each run prints one JSON line to the journal: `exported_counts` and `pruned_counts` per table, `kept_counts`, `transactions`, `largest_batch`, `busy_waits`, `foreign_key_check`, `off_host`, `action_log_store_busy_in_run` (refusals `store_busy` the action log recorded after the run's snapshot) and `started_at_epoch`/`ended_at_epoch`.

Read back after the first run (`systemctl start ap-store-archive.service`):

```sh
journalctl -u ap-store-archive.service -o cat | grep '"pruned_counts"' | tail -n 1 | python3 -m json.tool
ls -l /var/lib/agent-platform/store-archive
python3 -I -B /root/workspace/platforms/lifecycle-platform/scripts/ap-store-archive --read fn_calls:<seq> --out /var/lib/agent-platform/store-archive
journalctl --since '<started_at>' --until '<ended_at + 60 s>' | grep -c store_busy   # refusals of the engine's writers during the run
stat -c '%s %n' /var/lib/ontology-platform/ont/v2/work.sqlite   # once a day for three days: the growth per day
```

`--read <table>:<key>` prints the archived row (key `seq` of `fn_calls` and `action_log`, `sequence` of `history`, `action_seq:ordinal` of `action_edits`) as one JSON line, exit 0; absent: exit 1 and nothing on stdout. `--older-than-days` stays accepted and sets the 30-day window. The monthly restore drill reads one archived row back (section "Monthly restore drill").

Undo: `systemctl disable --now ap-store-archive.timer`; the unit files, the archive directory and the files on the remote stay. Rows already deleted come back only from the archive files (`--read`) or a backup.

## Storage telemetry

`scripts/ap-storage-check` inspects the SQLite stores, `ont --sql-store <store> describe` byte size (`describe_bytes`), and the vector corpus read-only against ADR-001 Stage 3 thresholds; when `ont describe` fails (exits non-zero, times out, or cannot run), it records `status: "warn"` with `measurement_failed` naming `describe_bytes` and its `cause` (not a Stage 3 trigger). With `--record <path>` it appends one compact JSON line per run to the JSONL time series (created mode `0644`, never rewriting earlier lines); with `--fail-on-measurement-failure` (set on `ap-storage-check.service`) it exits 1 only when `measurement_failed` is non-empty so `ap watch`'s `services` detector reports `failed ap-storage-check.service`, while a Stage 3 trigger stays `status: "warn"` in stdout and the `--record` line and exits 0 under the unit (`--fail-on-warn` stays available for manual use). Reason: a met Stage 3 trigger opens a finding: `ap watch`'s `storage` detector reads the newest `--record` line and opens one finding per met trigger (`stage3 <metric> <target>`, severity `act`), sees it again while it stays met and closes it once a newer line no longer holds it (`specs/ap/watch.md` R52), while a broken measurement keeps a watch finding of its own (`failed ap-storage-check.service`), which a dismissed or long-standing capacity finding can never hide (`/root/workspace/external/reference-docs/palantir/docs/foundry/health-checks/checks-reference.md:52-53`, `watching-checks.md:41`). `ap-storage-check.timer` starts `ap-storage-check.service` daily at `03:20:00 UTC` (`Persistent=true`); `ap deliver` installs and enables both (`specs/ap/deliver.md` R48 to R50).

`scripts/ap-storage-check` also validates `backup.json` (`archive_hook_config`) and `AP_ARCHIVE_STATE/hook-last.json` (`archive_hook_status`) fail-closed via `O_RDONLY | O_NOFOLLOW` (max `65536` bytes): missing, symlinked, malformed, invalid, future-timestamped, or stale (`> 36h`) status appends `measurement_failed` (exit `1` -> `ap watch` `services` detector). `consecutive_degraded_cycles >= 2` or `remote_ok == false` emits `stage3_triggers` metric `archive_hook_degraded` (exit `0` -> `ap watch` `storage` detector). Live `/` free space `< 15 GiB` is evaluated independently of `hook-last.json` and emits `root_free_gib_critical` (`stage3_triggers`, exit `0` -> `ap watch` `storage` detector). `ap-storage-check.service` runs as `root` (verified able to read `0700` `/var/lib/agent-platform/archive` and `0644` `/etc/agent-platform/backup.json`).

```sh
systemctl is-enabled ap-storage-check.timer
tail -n 1 /var/lib/agent-platform/storage-check.jsonl | python3 -m json.tool
```

Undo: `systemctl disable --now ap-storage-check.timer`; the unit files and `/var/lib/agent-platform/storage-check.jsonl` stay.

## The CPU quota

The persistent CPU ceilings of `agents.slice` (`CPUQuota=120%`) and `system.slice` (`CPUQuota=40%`), their budget, their install and read-back and their undo are in `host/deployments/cpu-ceiling/README.md`. The turn of `ap quota`, with its `ap-quota.service` and `ap-quota.timer`, is retired: no running code sets a slice's quota at runtime, and the persistent `CPUQuota` of `agents.slice` and `system.slice` is those two drop-ins.

The policy file (`/etc/agent-platform/policy.json`, or the path in `AP_POLICY_FILE`) names the slice in its member `quota`. The member is read by `ap work`, which bounds its starts by it (`specs/ap/work.md` R13), and by `ap policy check` (`specs/ap/policy.md` R12):

```json
{"quota": {"slice": "agents.slice", "busy_limit": 90, "margin": 5, "floor": 60, "ceiling": 120}}
```

Only `slice` is required. The values are per cent: `busy_limit` of all CPUs, `margin` of all CPUs kept under it, `ceiling` and `floor` of one CPU (the `ceiling` is the value the slice's persistent setting holds). `ap run` does not read the member.

Read the slices' ceilings:

```sh
systemctl show -p CPUQuotaPerSecUSec agents.slice system.slice     # 1.200000s is 120 %, 400ms is 40 %
```

## The dispatch pass

`ap work` (`specs/ap/work.md`) is one pass: under the lock `work.lock` of the units directory it reads the units of the store and the run units of the service manager once, starts each unit that may start now as `ap unit run <key>` in a transient unit `<prefix>-<key>.service` of the policy's slice, and notes on every `ready` unit that does not start what it waits on (`waits_on`). `ap-work.service` (`Type=oneshot`, run of `/usr/local/bin/ap work`, `TimeoutStartSec=300`, no `Slice=`: the pass runs outside the slice it fills) is one pass; `ap-work.timer` starts the first one two minutes after boot and each next one sixty seconds after the last ended. A run the pass starts is a transient unit of its own: the end of the pass's service does not end it, and the next pass sees it in flight. Each pass is a new process of the installed `ap`: a delivery of `ap` reaches the next pass with no restart.

The policy file (`/etc/agent-platform/policy.json`) holds the member `work`; without it the pass answers `{"skipped":"no work"}` and starts nothing:

```json
{"work": {"slots": 3, "slice": "agents.slice", "prefix": "ap-unit"}}
```

Each member is optional: `slots` (1 to 16) is the number of units in flight, `slice` the slice of the runs, `prefix` the beginning of the name of each run's unit. The units directory is the member `units.directory` that `ap unit run` reads; when the policy has `quota` (section "The CPU quota"), a unit starts only while the busy share is at or under `quota.busy_limit` and the load outside the slice leaves it at least `quota.floor`. A `prefix` of `ap` would read the services `ap-work`, `ap-deliver` and `ap-quota` as runs of units named `work`, `deliver` and `quota`: keep the default, or another prefix that no other service of the host begins with.

The service gives a run `HOME=/root` and `PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin` (and `LANG` and `USER` where the service manager sets them); the stages need the CLIs and every program a stage or an acceptance check calls (Node.js for a repository whose check needs it, `cargo`). Where any of them lies outside these directories, add at install the drop-in `/etc/systemd/system/ap-work.service.d/path.conf` with the lines `[Service]` and `Environment=PATH=<the directories of the CLIs and the other programs>:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin`, as for `cargo` above.

`ap deliver` installs `ap-work.service` and `ap-work.timer` and enables the timer (section "The unit files"); without the member `work` in the policy file each pass starts nothing.

Read the state:

```sh
systemctl list-timers ap-work.timer
journalctl -u ap-work.service -n 5 -o cat             # one answer per pass: started, cut, not_restarted, waiting, in_flight
systemctl list-units 'ap-unit-*'                      # the runs in flight
```

A unit listed under `cut` (a `running` unit no run holds) or `not_restarted` (its run ended with the unit as it was, or a pass was killed between its file `started` and the start) is started by no pass: read why with `ap status <key>` and call `ap unit run <key>`.

The switch: remove the member `work` from the policy file. The next pass starts nothing; the runs in flight go on.

Undo: disable the timer and wait until a pass that is going on has ended; the unit files stay in place. The runs in flight go on.

```sh
systemctl disable --now ap-work.timer
systemctl is-active ap-work.service                   # until it answers inactive or failed, not activating
```

## The merge train

`ap merge run` (`specs/ap/merge.md`) serves each declared trunk once a pass, at most one merge a trunk, one thread and one lock file a trunk (`/var/lib/agent-platform/merge.lock.<trunk key>`, without blocking; a trunk another pass holds is listed `busy`) so that a wait for one trunk's check delays no other trunk, builds deterministic candidates, waits for required checks (`merge.check_minutes`, default 90), lands without bypass or force push (on `park-kyungchan/lifecycle-platform` the rulesets of `main` list no bypass actor, as `github/apply --check` reads them; a landing that would need one stops, `specs/ap/merge.md` R14), reads the real branch back before closing, and starts `ap-deliver.service` after a landing. `ap-merge.service` (`Type=oneshot`, `Slice=agents.slice`, `Nice=10`, `Environment=ONT_ROLE=train`, `Environment=HOME=/root`, `PATH` matching `ap-work.service` so `git`, `gh` and `openssl` are on the path and `gh` reads `/root/.config/gh`, the R52 confinement lines, `SuccessExitStatus=10`, and no `TimeoutStartSec` so a run can wait `merge.check_minutes` per merge) holds no credential of its own: it uses the host's `gh` login and the Lead's App as `ap unit run` does. `SuccessExitStatus=10` treats a pass in which one merge landed and another closed without landing as routine; exit 11 (merges tried, none landed) and exit 12 (a trunk ended in an error of `git`, `gh`, or the store) fail the unit. `ap-merge.timer` (`OnBootSec=1min`, `OnUnitInactiveSec=1min`) provides the one-minute fallback sweep; `ap deliver` installs both and enables the timer (`specs/ap/deliver.md` R48 to R50).

Declare each repository's trunk once with `declare_trunk` (read `ap merge status` or `ont search` for `object_type: "trunk"` first, since `declare_trunk` refuses `trunk_exists`):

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
      "native_key": "<owner>/<name>:main"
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
systemctl is-failed ap-merge.service
journalctl -u ap-merge.service -n 10 -o cat
ap merge status
printf '{"object_type":"merge","limit":20}\n' | ont search
```

Undo (how to stop the train): disabling the timer alone does NOT stop the train, because each `ap merge request` starts `ap-merge.service` (`specs/ap/merge.md` R2). Put an active hold on the trunk first with `set_hold` (an active hold refuses both `request_merge` and `start_merge` with `held`, so neither `ap merge request` nor a started worker lands anything), then disable the timer and stop the service. `specs/ap/merge.md` R11's restart read recovers a run stopped midway (rebuilding the candidate and reading the branch before closing `landed`, `base_moved`, or `failed`, or resuming at R7). Lifting the hold (`lift_hold`) requires the owner's word (`grant_owner_word` with `act_class: "hold_lift"`), so restarting a stopped train is not a Lead-only act.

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
      "native_key": "<owner>/<name>:main"
    },
    "effect": "merges on <owner>/<name>:main",
    "until": "<condition to lift the hold>"
  }
}
JSON
systemctl disable --now ap-merge.timer
systemctl stop ap-merge.service
systemctl is-active ap-merge.service                   # until it answers inactive or failed, not activating
```

## Routes

`ap route index` (`specs/ap/route.md`) writes one record per heading of each `*.md` file at `origin/main` of lifecycle-platform (the engine's `engine/` included; after `git fetch origin main` in the clone the policy's `repositories` names for it; no checkout is read or changed) and of the installed shared instructions under `/root/.agents`, and one per component of each repository's `map.json`, into `/var/lib/agent-platform/route`, which the store's sources `sections` and `components` read (schema version 14), and indexes the two sources. `ont fn route` answers from them. `ap-route.service` (`Type=oneshot`, run of `/usr/local/bin/ap route index --prune` with the repository and `--instructions /root/.agents`, in `agents.slice`, `Nice=10`) is one run; `ap-route.timer` starts it every ten minutes (`OnCalendar=*:0/10`, `Persistent=true`). With `--prune`, the files of a repository the service no longer names are removed and their sections retracted. A fetch that fails (also on Git's ref lock while `ap deliver` or `ap unit ready` fetches the same clone) keeps that repository's previous file until the next run; the other way round, their fetch can fail on this run's lock for the seconds it holds it, and they recover on their next run. The Academy's repository is never named: the command refuses an `education-` or `academy-` name.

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

`ap watch` (`specs/ap/watch.md`) is one pass: under the lock `pass.lock` of `/var/lib/agent-platform/watch/` the eleven detectors read the host (`storage` the newest line of `/var/lib/agent-platform/storage-check.jsonl`, one finding per met Stage 3 trigger), and the pass opens, sees again, reopens and closes findings of the store whose detector is `watch:<name>`; it writes nothing else but its `state.json` and `alerts.json` (the open findings the owner is told of by LINE, `specs/ap/watch.md` R57), and it stops, starts, restarts and kills nothing:

- `delivery`: reads `/var/lib/agent-platform/deliver/last.json` for age, end state and checkout forwarding.
- `login`: compares the SSH and sudoers login path with `login.json` (the TOTP secret file by `stat` alone).
- `services`: lists failed systemd units and timers that have not fired within three intervals.
- `host`: checks disk free space, `agents.slice` `memory.events` `high` rises, `apt` history and old CLI processes; when the policy names `hosts.pc`, it reads the newest check of the PC of the last 60 minutes in `checks.jsonl` and `door.jsonl` and keeps `pc down` open while that check fell back (`pc_unreachable` or `pc_lost`): the finding asks the user to run `Start-ScheduledTask -TaskName ap-checks-keepalive` on Windows, never restarts it by itself.
- `records`: checks `/var/lib/agent-platform/backup/last.json` and recent store actions for stale local or remote backups, and the second store's record beside it for its remote copy.
- `accounts`: checks Claude account `.credentials.json` expiry (only the expiry timestamp is kept) and recent `run` usage limits (`>= 0.9`).
- `checks`: checks GitHub `main` workflow conclusions, open Dependabot alerts, settings drift from `settings.json` (written hourly by `ap watch --read-settings`), and stage-token expiry for policy repositories.
- `runtimes`: checks `--version` and `--help` flags of `claude` and `agy` against the flags `ap run` invokes.
- `drift`: compares by SHA-256, without fetching, four sources, the first three at the commit K the installed `ap` names, read from delivery's clone `/var/lib/agent-platform/deliver/lifecycle-platform` (`specs/ap/watch.md` R34): the files listed in `host/deployments/host-artifacts.json`; the unit files of `deploy/`, with `/etc/systemd/system/<name>`; the files of `host/etc/`, `host/etc/x` with the host's `/etc/x` (between the delivery that installs K and the Lead's change of the member `etc`, the operations repository's installer still writes the host's policy, from a source with the same bytes at the import; a merge there in that window is a `drift` finding until the change); and, when the policy names a valid `apcheck@<node>` in `hosts.pc.ssh` and the PC is reachable, the checks account's `ont` binary (read-only digest probe over `tailscale ssh`, `specs/ap/watch.md` R33) against the host's `/usr/local/bin/ont`.
- `credit`: when the policy has the member `api` (`specs/ap/api.md` R3), reads the runs of role `batch` of the store by the rule `ap api batch` counts with: the month's counted spend at 80 % of a stop (`stop standard`, `stop soak`), a batch run still running more than 26 hours after its start (`unsettled <run>`), and the key file's mode by `stat` alone, never its bytes (`key mode`, urgent, when it is not a regular file of mode 600); without the member it reads nothing and its findings are neither seen nor closed.

`ap-watch.service` (`Type=oneshot`, run of `/usr/local/bin/ap watch`, `Nice=10`, `TZ=UTC` so that `systemctl` prints the times the pass reads in UTC, a `PATH` with `/usr/sbin` for `sshd`, no `Restart=`) is one pass; `ap-watch.timer` starts one at every fifth minute (`OnCalendar=*:0/5`) and makes up no pass missed while the host was down. `ap-watch-settings.service` (`Type=oneshot`, run of `/usr/local/bin/ap watch --read-settings`, `Nice=10`, `CPUQuota=15%`, `TimeoutStartSec=600`, same `Environment=` and hardening lines, no `Restart=`) runs `github/apply --check` hourly under `settings.lock` (never `pass.lock`) and writes `/var/lib/agent-platform/watch/settings.json`; `ap-watch-settings.timer` starts it on `OnCalendar=hourly` (`AccuracySec=1s`, `Persistent=false`). `ap-quota-feed.service` (`Type=oneshot`, run of `/usr/local/bin/ap watch --feed-quota`, `Nice=10`, `CPUQuota=100%`, `TimeoutStartSec=240`, `TZ=UTC`, `HOME=/root`, `ONT_ROLE=watch`, `AP_ORCHESTRATE_DIR=/var/lib/agent-platform/orchestrator` (the directory `ap orchestrate` uses on this host; without the variable the feed emits no event), a `PATH` holding the `agy` and `codex` binary directories and `/usr/local/bin`, same hardening lines, no `Restart=`) updates `quota-agy`, `quota-codex` and `quota-claude` `credit_pool` rows hourly under `quota.lock` (never `pass.lock` or `settings.lock`); `ap-quota-feed.timer` starts it at `:30` every hour (`OnCalendar=*:30:00`, `AccuracySec=1s`, `Persistent=false`). Each pass, settings read and quota feed is a new process of the installed `ap`: a delivery of `ap` reaches the next run with no restart. The answer of each pass is one line in the journal. After a quota feed pass, each routed account whose weekly window reads under 20 percent left gives one `quota_weekly_low` event in the orchestrator's inbox, once a window (`specs/ap/watch.md` R40); register the rule that turns it into one `notify:local` line once after the install, with the JSON of `default_quota_weekly_low_rule` (`crates/ap/src/orchestrate.rs`) on the standard input of `ap orchestrate rule`, read back with `ap orchestrate status`; undo: the same call with `enabled` false. Read the installed variable with `systemctl show ap-quota-feed -p Environment`.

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

The scheduled systemd units `ap-api-nightly.{service,timer}` and `ap-api-weekly.{service,timer}` were retired and removed from `deploy/` under `hold-api-key-breach-20261126` so `ap deliver` can never re-install or re-enable API-key timers. Historical pass directories under `/var/lib/agent-platform/api/drift/` remain as records; `evals/batch/queue` (`evals/batch/README.md`, section "The queue") is not scheduled by systemd.

Read historical spend if needed:

```sh
echo '{"parameters":{"month":"YYYY-MM"}}' | ont fn api_spend   # the month's spend by job
ap status                                             # the findings of batch:drift and watch:credit
```

## The status page

`ap-status-page.service` (`Type=oneshot`, `Nice=10`, `Environment=HOME=/root`, `TimeoutStartSec=1290`, `StateDirectory=agent-platform/status-page` mode `0755`, no `Restart=`) runs `/usr/local/bin/ap status --page` into `/var/lib/agent-platform/status-page/status.txt.new`, removes that file and exits 1 when `ap` fails, and otherwise renames it over `/var/lib/agent-platform/status-page/status.txt`. Nothing else is written, so a failed run keeps the previous page and a reader never sees a half-written file. `ap-status-page.timer` starts it every hour at minute 33 (`OnCalendar=*:33`, `AccuracySec=10s`, `Persistent=false`: a run missed while the host was down is not made up at boot). Each run is a new process of the installed `ap`, so a delivery of `ap` reaches the next run with no restart. The page is the lines of `ap status --text` and, after them, each open intent's brief, flow and week's cost, the flow, cost and month's API spend of all, and the hosts, machines and accounts with their capacity (`specs/ap/status.md` R47 to R53); the `ap status --page` run asks no step after 600 seconds, so `TimeoutStartSec=1290` is those 600 seconds, the 630 seconds of one `ont fn` begun just before them, and 60 to print and rename. A run longer than an hour delays the next one: a timer that elapses while its service is still active leaves it running and starts no second run (systemd.timer(5)). A run that passes `TimeoutStartSec` (a brief or the rows of the flow begun before the bound and slow past it) is killed and leaves the previous page, whose first line's `at` shows its age.

`ap deliver` installs `ap-status-page.service` and `ap-status-page.timer` with an `ap` that has `ap status --page` and enables the timer (section "The unit files"). For a first run now, and to read it, as root:

```sh
systemctl start ap-status-page.service
systemctl is-failed ap-status-page.service
stat -c '%y' /var/lib/agent-platform/status-page/status.txt
head -n 1 /var/lib/agent-platform/status-page/status.txt
```

Read `stat -c '%y'` and the `status <time>` first line again after the next timer run (`systemctl list-timers ap-status-page.timer`) to verify that the file is rewritten every hour.

Save the present `tailscale serve` configuration first in a subshell with `set -C` (so a second install never replaces the saved file), then publish `/var/lib/agent-platform/status-page/status.txt` and read it back:

```sh
(set -C; tailscale serve status --json > /var/lib/agent-platform/status-page/serve.before.json)
tailscale serve --bg --yes /var/lib/agent-platform/status-page/status.txt
tailscale serve status
curl -sS -D - https://<host>.<tailnet>.ts.net/
```

The `curl` response answers with `Content-Type: text/plain; charset=utf-8` and the current `status <time>` line. Every device that the tailnet's access policy lets reach this host on port 443 can read the page; it is never offered with `tailscale funnel`.

Undo: reset the serve configuration, replay one `tailscale serve --bg` per handler listed in `/var/lib/agent-platform/status-page/serve.before.json` (none when it is `{}`) with `--https=<port>` for an `HTTPS` port, `--http=<port>` for an `HTTP` port, `--tcp=<port>` for a TCP forward, and `--set-path=<mount>`, compare `tailscale serve status --json` against the saved file with `diff`, then disable the timer; the unit files stay in place:

```sh
tailscale serve reset
# Replay any handlers from /var/lib/agent-platform/status-page/serve.before.json here when it is not `{}`.
tailscale serve status --json | diff -u /var/lib/agent-platform/status-page/serve.before.json -
systemctl disable --now ap-status-page.timer
systemctl is-active ap-status-page.service            # until it answers inactive or failed, not activating
```

`/var/lib/agent-platform/status-page/` (`status.txt` and `serve.before.json`) stays; remove it by hand when no longer needed.

## The hourly measure

`ap-measure-sessions.timer` fires at minute 50 of every hour (UTC) and `ap-measure-sessions.service` runs one step, `ap measure sessions` with its default `--since` (`specs/ap/measure.md` R19), with the role `measure`, so that a run is measured within an hour of its end and `ont fn cost` answers `unmeasured` only for runs started after the last hourly pass. It has no `Persistent=`: a missed hour is caught by the next one. It is the one timer of the measures: no timer runs `ap measure routing`, which the Lead runs by hand (`specs/ap/routing.md` R13).

```sh
systemctl is-enabled ap-measure-sessions.timer                  # enabled after the delivery that installs it
journalctl -u ap-measure-sessions.service -o cat | tail -n 1   # the last hourly pass: failed {} and exit 0
```

Undo of the hourly pass: `systemctl disable --now ap-measure-sessions.timer`; the runs it recorded or measured stay.

The routing pass by hand (`specs/ap/routing.md` R9 to R12): it applies nothing without the policy's member `routing`; with it, it opens, sees again, reopens or closes the findings `routing-bar-<runtime>-<model>-<kind>` of the detector `ap-routing`, which hold a tier off a kind of work at `ap unit add`, `amend`, `ready` and in the dispatch pass. Undo of a bar: remove the member `routing` from the policy file (nothing is then refused, held or applied for a tier); a bar is lifted by the Lead's `close_finding` or, for good, `dismiss_finding`.

## The tailnet Ontology server (ont-serve)

`ont-serve.service` runs `/usr/local/bin/ont serve --bind 100.95.133.99:7432` as a long-lived `Type=simple` service (`Restart=on-failure`, `RestartSec=5`, `Nice=10`, `Environment=TZ=UTC`, all eleven R52 confinement lines, and no `Environment=ONT_ROLE=` or `ONT_AGENT=`: `ont serve` authenticates remote peers over Tailscale and never inherits server `ONT_ROLE`).

### First delivery of pin-srv

History: this step was done under the retired engine pin; the engine clone it names is no longer made, and an engine is now installed as "An engine change" says.

Because the `ap` installed before `pin-srv` runs `roles_step` before `engine_install`, letting it deliver `pin-srv` directly would write `ts:park-kyungchan@github` into `roles.json` before the new `ont` is installed. Before or right after merging `pin-srv`, stop the timers and install `ont` `3a1eda9f95d731ab3a43ba9afa7336e965c0c04b` first, then run `ap deliver`:

```sh
systemctl stop ap-deliver.timer ap-work.timer
systemctl is-active ap-deliver.service       # must be inactive or failed, not activating
bash /var/lib/agent-platform/deliver/ontology-platform/scripts/install-ont.sh install 3a1eda9f95d731ab3a43ba9afa7336e965c0c04b
ont --version                                # ont 0.1.0 3a1eda9f95d731ab3a43ba9afa7336e965c0c04b
ap deliver < /etc/agent-platform/deliver.json
systemctl start ap-deliver.timer ap-work.timer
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

## The regroup cutover

The repositories of the host were regrouped by function into two, on the user's decision of 2026-11-24, which also
delegates every step below to the Lead. This section is that procedure, step by step: what each step does, its command, its
read-back and its undo. Each step starts only after the read-back of the step before it shows what it says.

| Repository on GitHub | At the cutover |
| --- | --- |
| `park-kyungchan/agent-platform` | renamed `park-kyungchan/lifecycle-platform` (this repository: `ap`, `content/`, `engine/`, `host/`); not archived |
| `park-kyungchan/education-platform` | renamed `park-kyungchan/academy-platform` (the Academy's domain); not archived |
| `park-kyungchan/ontology-platform` | archived (the engine is `engine/` here) |
| `park-kyungchan/agent-vps-operations` | archived (the host's configuration is `host/` here) |
| `park-kyungchan/education-dc-gang-a` | archived |
| `park-kyungchan/education-problem-edit` | already archived: read back only |

`bible-commentary-station` is neither renamed nor archived. The installed paths keep their names:
`/etc/agent-platform`, `/var/lib/agent-platform` and `/var/lib/ontology-platform` (the store) are host paths, not
repository names, and so are the names of the services `ap-*` and `ont-*`. The only paths of the host's installed
state that move: delivery's clone `/var/lib/agent-platform/deliver/agent-platform`, which becomes
`/var/lib/agent-platform/deliver/lifecycle-platform` in the switch of step (f), and the two stage-token files of
step (f). The store's backup needs no remote (the user's decision of 2026-11-24): no step waits for a copy of the store
off the host. A GitHub rename keeps the old name redirecting (web, API and Git), so a domain crate that pins this
repository by its old URL keeps resolving.

What reads an old name after the cutover. A record of the store keeps the repository it was stored under: a unit, a
review, an install attempt of `park-kyungchan/agent-platform`. `ap` reads an old name as its new one wherever it maps a
repository to a clone, a stage token or a review (`specs/ap/unit.md` R55), so a review stored under the old name still
accepts a merge of the new one, and an install attempt names the repository of the review that accepts it (which the
store's `start_install` compares exactly); `ontology/migrate` rewrites no stored value. A unit that has not ended and
whose `repository` is an old name is amended to the new name in step (f) and plan-reviewed again before its next start.

### Before the approval

The Lead's owed rows, in a worktree of this head: the rehearsal of the work schema, whose last line is
`v28 renamed checkout: ok`, and the list of units not ended under an old name (amended in step (f)):

```sh
bash ontology/rehearsal.sh "$(command -v ont)" | tail -n 1                      # v28 renamed checkout: ok
for r in park-kyungchan/agent-platform park-kyungchan/education-platform; do
  printf '{"object_type":"unit","where":{"eq":["repository","%s"]},"limit":1000}' "$r" | ont search \
    | python3 -I -c 'import json,sys; v=json.load(sys.stdin); [print(o["id"]["native_key"], o["head"]["fields"]["state"]["value"]) for o in v["result"]["objects"] if o["head"]["fields"]["state"]["value"] not in ("merged","done","dropped")]'
done
```

Then the timers stop, before the Lead approves this head (the approval merges it), so that nothing delivers the merged
head early and no pass starts a unit:

```sh
systemctl stop ap-deliver.timer ap-work.timer ap-api-nightly.timer ap-api-weekly.timer
systemctl is-active ap-deliver.timer ap-work.timer ap-api-nightly.timer ap-api-weekly.timer   # inactive, four times
systemctl is-active ap-deliver.service ap-work.service ap-api-nightly.service ap-api-weekly.service   # none active or activating
```

Undo: `systemctl start` of the four timers. The Lead approves this head (`ap unit approve`) only after that read-back,
and before steps (c) and (d): the approval's token call still names the old repository. The timers start again only at
the end of step (f).

### (a) Every branch and tag of an archived repository is on GitHub

Before an archive, every branch and tag of its checkout is on GitHub at the same commit: GitHub is its copy off the
host. The command reads references only, no file of a tree:

```sh
scratch=$(mktemp -d)
for r in ontology-platform agent-vps-operations education-dc-gang-a; do
  c=/home/palantirkc/platforms/$r
  test -d "$c" || { echo "$r: no checkout on this host"; continue; }
  git -C "$c" for-each-ref --format='%(objectname)%09%(refname)' refs/heads refs/tags | sort > "$scratch/$r.local"
  git ls-remote --heads --tags "https://github.com/park-kyungchan/$r.git" | grep -v '\^{}$' | sort > "$scratch/$r.remote"
  echo "$r: $(comm -23 "$scratch/$r.local" "$scratch/$r.remote" | wc -l) missing"
done
```

Read-back: each repository answers `0 missing` (or has no checkout here). A branch or tag that is missing is pushed,
or the user decides about it, before its archive. Undo: none; the step only reads.

### (b) No process works in a checkout that moves

No process has its working directory under `/home/palantirkc/platforms/agent-platform` or
`/home/palantirkc/platforms/education-platform`. Read with `ps`; no session is stopped or sent input: the step waits
and reads again until nothing is printed.

```sh
ps -e -o pid= | while read -r p; do d=$(readlink "/proc/$p/cwd" 2>/dev/null) || continue
  case "$d/" in /home/palantirkc/platforms/agent-platform/*|/home/palantirkc/platforms/education-platform/*) echo "$p $d";; esac
done
```

Read-back: nothing printed. Undo: none.

### (c) The archive of the absorbed repositories

```sh
for r in ontology-platform agent-vps-operations education-dc-gang-a; do gh repo archive "park-kyungchan/$r" --yes; done
for r in ontology-platform agent-vps-operations education-dc-gang-a education-problem-edit; do
  gh repo view "park-kyungchan/$r" --json isArchived --jq .isArchived          # true, four times
done
```

Undo: `gh repo unarchive park-kyungchan/<name> --yes`, then the same read answers `false`.

### (d) The rename of the two regrouped repositories

From this step until the read-back of the switch in step (f), no unit starts or runs (the hold): `ap-work.timer` is
stopped, and the Lead starts none by hand. Before the rename, and again before step (f), `ap status --brief` shows no
unit running.

```sh
gh repo rename lifecycle-platform --repo park-kyungchan/agent-platform --yes
gh repo rename academy-platform --repo park-kyungchan/education-platform --yes
gh repo view park-kyungchan/lifecycle-platform --json name,isArchived --jq '"\(.name) \(.isArchived)"'   # lifecycle-platform false
gh repo view park-kyungchan/academy-platform --json name,isArchived --jq '"\(.name) \(.isArchived)"'     # academy-platform false
git ls-remote https://github.com/park-kyungchan/agent-platform.git HEAD        # the same commit as the next line: the old URL redirects
git ls-remote https://github.com/park-kyungchan/lifecycle-platform.git HEAD
```

Undo: the rename back, `gh repo rename agent-platform --repo park-kyungchan/lifecycle-platform --yes` (and
`education-platform` for the other); the same reads then answer the old names.

### (e) The checkouts and the remotes of the clones

The main checkout of this repository moves; the old path stays a symbolic link to it until this head's delivery is
read back at the end of step (f), so that every reader that still resolves the old path finds it. The Academy's
checkout moves under the user's delegation, by `mv` and `git -C <clone> remote set-url` only: no file of the Academy's
tree is read, and the Academy's own task repairs its worktrees.

```sh
cd /home/palantirkc/platforms
mv agent-platform lifecycle-platform && ln -s lifecycle-platform agent-platform
git -C lifecycle-platform remote set-url origin https://github.com/park-kyungchan/lifecycle-platform.git
git -C lifecycle-platform worktree repair
mv education-platform academy-platform
git -C academy-platform remote set-url origin https://github.com/park-kyungchan/academy-platform.git
git -C lifecycle-platform remote get-url origin; git -C academy-platform remote get-url origin   # the new URLs
readlink agent-platform                                                          # lifecycle-platform
git -C lifecycle-platform worktree list                                          # no worktree marked prunable
```

The clones under `/var/lib/agent-platform`: every clone whose remote names an old URL gets the new one; delivery's
clone `/var/lib/agent-platform/deliver/agent-platform` has no remote (delivery fetches by the request's `url`) and is
left alone here: it moves in the switch of step (f).

```sh
find /var/lib/agent-platform -maxdepth 4 -name .git -prune | while read -r g; do c=${g%/.git}
  git -C "$c" remote -v | grep -E 'park-kyungchan/(agent-platform|education-platform)(\.git)? ' && echo "  in $c"
done
git -C <clone> remote set-url origin https://github.com/park-kyungchan/<new name>.git   # for each clone printed above
git -C /var/lib/agent-platform/deliver/agent-platform remote                    # prints nothing
```

On the PC (when it is on), the installed pair is refreshed by `scripts/pc-pull.sh`, whose default URL names the new
repository; a clone of the user's on the PC is the user's own to move. The roster hook: from this move until
`/etc/gitconfig` is installed again in step (f), the system file's line for `platforms/agent-platform/` no longer
matches the moved checkout's Git directory, so no commit is made by hand in that checkout or its worktrees in that
window. Undo: `rm agent-platform && mv lifecycle-platform agent-platform`, `mv academy-platform education-platform`,
`git -C <clone> remote set-url origin <old URL>` for each clone changed, and `git -C agent-platform worktree repair`.

### (f) The delivery of this head, the stage tokens and the switch

The delivery runs with `/etc/agent-platform/deliver.json` as it is: its `repository` and `etc.repository` still
`park-kyungchan/agent-platform` (its `url` may stay the old one, which redirects), and delivery's clone
`/var/lib/agent-platform/deliver/agent-platform` in place, because the installed `ap`'s review match and the store's
`start_install` compare the repository of the merged head's review, stored under the old name, exactly.

First the two stage-token files that the new policy names, renamed by name; their content is not read:

```sh
cd /etc/agent-platform/credentials
mv stage-token-agent-platform stage-token-lifecycle-platform
mv stage-token-education-platform stage-token-academy-platform
test -f stage-token-lifecycle-platform && test -f stage-token-academy-platform && echo both
```

Undo: the two `mv` back. Then the Lead's own calls, as many as the engine, the schema and the pair need (each ends;
the next goes on), until one ends `current`:

```sh
ONT_ROLE=deliver ap deliver < /etc/agent-platform/deliver.json
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["target"], r["end"], r["code"], r.get("schema"), (r.get("etc") or {}).get("result"))'
ap --version                                                                     # names the source key; the merged head is target_commit of deploy-state.json
ap policy check
python3 -I -c 'import json; p = json.load(open("/etc/agent-platform/policy.json")); print(sorted(p["repositories"].items())); print(sorted(p["units"]["github"]["stage_tokens"].items())); print("engine/**" in p["units"]["approval"]["guarded"])'
```

Read-back: the end `current` with the policy installed (`etc` `installed` or `same`); `ap policy check` answers `ok`;
`repositories` holds exactly `park-kyungchan/lifecycle-platform` with the clone
`/home/palantirkc/platforms/lifecycle-platform` and `park-kyungchan/academy-platform` with
`/home/palantirkc/platforms/academy-platform`; `stage_tokens` exactly those two, at
`/etc/agent-platform/credentials/stage-token-lifecycle-platform` and `.../stage-token-academy-platform`; and `True`
for `engine/**`. Undo: the policy and the pair go back as section "Undo" and section "The configuration files" say
(the installer's kept copy). From this delivery until the switch below, the watch's `drift` cannot read its clone
under the new name: that finding is expected.

The stage tokens of the two archived repositories: the user revokes them in GitHub's token settings, and the user's
confirmation is the read-back the Lead waits for. Only then the Lead removes the two files by name; the removal is
irreversible:

```sh
rm /etc/agent-platform/credentials/stage-token-ontology-platform /etc/agent-platform/credentials/stage-token-agent-vps-operations
test ! -e /etc/agent-platform/credentials/stage-token-ontology-platform && test ! -e /etc/agent-platform/credentials/stage-token-agent-vps-operations && echo removed
```

The units not ended whose `repository` is an old name (the list of "Before the approval", read again now): each is
amended to the new name with `ap unit amend` (member `repository`), which changes its plan's digest, so each is
plan-reviewed again (`ap unit review`) before its next start.

The system Git configuration, from host/git/ of the merged head (in a worktree of it, in `host/`), keeping the present
file as the undo; when `/etc/gitconfig` holds lines that are not those of the old `git/system.gitconfig` (a
`git config --system` value), the `includeIf` lines alone are replaced and the other lines kept:

```sh
cp -p /etc/gitconfig /etc/gitconfig.before-cutover
install -m 0644 git/work.gitconfig git/clones.gitconfig git/alias.gitconfig /usr/local/lib/agents-git/
install -m 0755 git/hooks/pre-commit /usr/local/lib/agents-git/hooks/pre-commit
install -m 0644 git/system.gitconfig /etc/gitconfig
for f in work clones alias; do cmp git/$f.gitconfig /usr/local/lib/agents-git/$f.gitconfig; done
cmp git/hooks/pre-commit /usr/local/lib/agents-git/hooks/pre-commit; cmp git/system.gitconfig /etc/gitconfig
grep -nE 'platforms/(agent-platform|ontology-platform|agent-vps-operations|education-platform)/' /etc/gitconfig   # prints nothing
```

Undo: `cp -p /etc/gitconfig.before-cutover /etc/gitconfig` and the files of `/usr/local/lib/agents-git/` from the
commit installed before.

The switch, after the read-back of this head's delivery: the request names the new repository, and delivery's clone
takes the new name. The request is changed in its members `repository`, `url`, `etc` and `checkouts` (each path
`/home/palantirkc/platforms/agent-platform` or `.../education-platform` gets the new name); every other member stays:

```sh
cp -p /etc/agent-platform/deliver.json /etc/agent-platform/deliver.json.before-cutover
python3 -I - <<'PY'
import json, os
path = "/etc/agent-platform/deliver.json"
r = json.load(open(path))
new, url = "park-kyungchan/lifecycle-platform", "https://github.com/park-kyungchan/lifecycle-platform.git"
r["repository"], r["url"] = new, url
r["etc"] = {"repository": new, "url": url}
moved = {"/home/palantirkc/platforms/agent-platform": "/home/palantirkc/platforms/lifecycle-platform",
         "/home/palantirkc/platforms/education-platform": "/home/palantirkc/platforms/academy-platform"}
if "checkouts" in r:
    r["checkouts"] = [moved.get(c, c) for c in r["checkouts"]]
with open(path + ".new", "w") as f:
    json.dump(r, f, indent=2); f.write("\n")
os.chmod(path + ".new", 0o644)
PY
ap deliver check < /etc/agent-platform/deliver.json.new && mv /etc/agent-platform/deliver.json.new /etc/agent-platform/deliver.json
mv /var/lib/agent-platform/deliver/agent-platform /var/lib/agent-platform/deliver/lifecycle-platform
ONT_ROLE=deliver ap deliver < /etc/agent-platform/deliver.json
python3 -I -c 'import json; r = json.load(open("/var/lib/agent-platform/deliver/last.json")); print(r["end"], r["code"], r.get("install"))'
systemctl cat ap-api-nightly.service | grep ExecStart                           # .../deliver/lifecycle-platform/evals/batch/queue
test -f /var/lib/agent-platform/deliver/lifecycle-platform/evals/batch/queue && echo queue
git -C /var/lib/agent-platform/deliver/lifecycle-platform remote                # prints nothing
```

Read-back: `ap deliver check` answers `ok`; the last call ends `current` and makes no new install attempt; the
service names the clone under the new name and the queue is there. Undo:
`mv /var/lib/agent-platform/deliver/lifecycle-platform /var/lib/agent-platform/deliver/agent-platform` and
`cp -p /etc/agent-platform/deliver.json.before-cutover /etc/agent-platform/deliver.json`.

Then the old path of the checkout goes, and the timers start again; the hold ends:

```sh
test -L /home/palantirkc/platforms/agent-platform && rm /home/palantirkc/platforms/agent-platform
test ! -e /home/palantirkc/platforms/agent-platform && echo gone
systemctl start ap-deliver.timer ap-work.timer ap-api-nightly.timer ap-api-weekly.timer
systemctl is-active ap-deliver.timer ap-work.timer ap-api-nightly.timer ap-api-weekly.timer     # active, four times
```

Undo: `ln -s lifecycle-platform /home/palantirkc/platforms/agent-platform`; `systemctl stop` of the four timers.

### (g) The rulesets under the new names

In a worktree of the merged head, `github/apply --check` (it only reads) compares both repositories under their new
names (section "Who applies" of `github/README.md`):

```sh
python3 -I -B github/apply --check
```

Read-back: `park-kyungchan/lifecycle-platform` answers `same`; `park-kyungchan/academy-platform` answers as it did
before the rename (its finding stays expected until the App is installed there, `github/README.md`). Undo: none; the
step only reads.

### (h) The criterion

A grep of the old repository names over the policy, the delivery request, the installed services and the installed
instructions prints nothing. It names exactly the owner-qualified names, the checkout paths, the token files and
delivery's clone; the installed paths `/etc/agent-platform`, `/var/lib/agent-platform` and `/var/lib/ontology-platform`
are not among them, and `/etc/agent-platform/deliver.json.before-cutover` (the undo of the switch) is not read:

```sh
grep -rnF \
  -e park-kyungchan/agent-platform -e park-kyungchan/education-platform -e park-kyungchan/ontology-platform \
  -e park-kyungchan/agent-vps-operations -e park-kyungchan/education-dc-gang-a -e park-kyungchan/education-problem-edit \
  -e platforms/agent-platform -e platforms/education-platform -e platforms/ontology-platform \
  -e platforms/agent-vps-operations -e platforms/education-dc-gang-a -e platforms/education-problem-edit \
  -e stage-token-agent-platform -e stage-token-education-platform -e stage-token-ontology-platform \
  -e stage-token-agent-vps-operations -e stage-token-education-dc-gang-a -e stage-token-education-problem-edit \
  -e deliver/agent-platform \
  /etc/agent-platform/policy.json /etc/agent-platform/deliver.json \
  /etc/systemd/system/ap-*.service /etc/systemd/system/ap-*.timer /etc/systemd/system/ont-*.service /etc/systemd/system/ont-*.timer \
  /root/.agents
for r in ontology-platform agent-vps-operations education-dc-gang-a education-problem-edit; do
  gh repo view "park-kyungchan/$r" --json isArchived --jq .isArchived          # true
done
for r in lifecycle-platform academy-platform bible-commentary-station; do
  gh repo view "park-kyungchan/$r" --json name,isArchived --jq '"\(.name) \(.isArchived)"'   # its own name, false
done
gh repo view park-kyungchan/agent-platform --json name --jq .name                 # lifecycle-platform: renamed, not archived
gh repo view park-kyungchan/education-platform --json name --jq .name             # academy-platform: renamed, not archived
```

Read-back: the grep prints nothing; the four archived repositories answer `true`; `lifecycle-platform`,
`academy-platform` and `bible-commentary-station` answer their own names and `false`; each old name of a renamed
repository answers the new name. Undo: none; the step only reads.

## The orchestrate rules

`orchestrate-rules.json` declares the rules of `ap orchestrate` whose effect writes to the store or starts a service (`specs/ap/orchestrate.md` R21, R22). `ap deliver` does not install it and no rule of it is on: each ships with `enabled` false (Design 11.5, the undo of an effect is its switch). `unit-used-on-install` watches `merge_installed` and `unit-used-on-run` watches `run_closed_for_use`; each event names its unit in the payload member `unit` (and, for a typed run, the run in `run`). For such an event the effect `unit:used` reads the unit, skips one already used, not merged or done, or whose use names nothing, reads the typed check of a line `use_check: <check>` of the unit's `use` or `notes` (Design 11.7 K6) and applies `record_use` (role `lead`, request id `<rule>-<event id>`, or, when that holds a byte `ont` refuses in a request id such as `:` or is over 64 bytes, its admitted 47-byte prefix and a 16-hex digest of rule and event id) only when it passes. Two kinds exist. A store check, `{"kind":"store","fn":"sql_next_units","args":{...},"pointer":"/...","equals":<json>}` (or `"view":"<name>"`), calls `ont fn` (or `ont render`) against the store and passes when the value at the JSON pointer equals `equals`. A command check, `{"kind":"command","argv":["/usr/local/bin/ap","--version"]}`, runs `argv` without a shell (an empty or relative `argv` and `sh`, `bash`, `env` and other shell wrappers are refused) outside the stage sandbox as a transient unit, `systemd-run --wait --pipe --collect --quiet -p ProtectSystem=strict -p ReadOnlyPaths=/ -p PrivateTmp=yes -p NoNewPrivileges=yes -p RuntimeMaxSec=300 -- <argv>`, so it reads the installed host with the file system read-only, and passes on exit 0; its trimmed standard output goes into the evidence. A mismatch, an absent pointer, a non-zero exit or a timeout records `effect_failed` and the `notify:local` fallback line, never a use; a `use_check:` line that is not such a typed object records `effect_failed` (`invalid_use_check`) and runs nothing. A run named by the event matches only when it is closed with state `ok`. A free-text use without `use_check` or typed run is recorded `skipped` (`free_text_use`) and stays owed to a Lead.

Turn one on after the install of the commit that holds it, from the delivered checkout:

```
jq '.rules[] | select(.name == "unit-used-on-install") | .enabled = true' /root/workspace/platforms/lifecycle-platform/deploy/orchestrate-rules.json | ap orchestrate rule
ap orchestrate status | jq '.rules[] | select(.name == "unit-used-on-install")'
```

Use: emit the event of an installed unit whose page declares a typed `use_check:` (for example `use_check: {"kind":"command","argv":["/usr/local/bin/ap","--version"]}`) and let the next tick (or `ap orchestrate tick`) take it; read the result in `ap orchestrate status` (`rule_runs`, the execution's `reason`) and the unit's `used_at` and `use_evidence`:

```
printf '{"id":"merge-installed:<unit>","event_kind":"merge_installed","payload":{"unit":"<unit>"}}' | ap orchestrate emit
ap orchestrate tick
```

`ap-orchestrate.service` stops a tick after `TimeoutStartSec=120` (the transient unit's own bound is `RuntimeMaxSec=300`): a `use_check` must end well within that under the timer, or the tick is cut and the attempt counts (after `1 + max_retries` attempts the effect ends `effect_failed`, reason `attempts_exhausted`). Undo: the same `jq` with `.enabled = false` into `ap orchestrate rule`; a use already recorded stays recorded.

`deliver-run-on-merge` watches `unit_merged` and has the effect `deliver:run` (`specs/ap/orchestrate.md` R22): the tick asks the door's one operation `deliver_run` (`specs/ap/door.md` R14), as the rule engine's own principal (root) and role `rule`, which queues `systemctl start --no-block ap-deliver.service` and returns; the service runs `ap deliver` on its fixed request `/etc/agent-platform/deliver.json`, as under its timer. The tick never builds and never waits: each later tick (every 5 minutes) reads `systemctl show ap-deliver.service` and the record `/var/lib/agent-platform/deliver/last.json` (the request's `state`) and concludes the delivery when the service has ended. One delivery is pending at a time (`ap orchestrate status`, member `deliver_run`); a merge that arrives meanwhile is folded into it and one more delivery follows it. A first pass that installed the engine alone (`target` `/usr/local/bin/ont`) is followed at once by the second pass, which installs the pair. Success is `current` or `installed` with no unit file `failed` (and no code `units_failed`), `etc` null, `same` or `installed`, and `merges.failed` 0. A refusal `attempt_running`, `busy`, `build_busy` or `deliver_ci_pending` is asked again on the next tick, at most `max_retries` times, then left to `ap-deliver.timer` with no finding. Every other end (`failed`, `failed_restored`, `not_started`, `unrecorded`, any other refusal such as `not_accepted`, `pair_differs`, `suppressed`, `held_by_rollback`, `attempts_exhausted`, a failed check of a success, no record) opens, sees again or reopens the finding `deliver-run-<reason>` (detector `ap-deliver-run`, severity `act`, role `lead`), enqueues the event `deliver_terminal` for a later rule and stages the `notify:local` line. `ap-deliver.timer` stays the fallback, and the rule is its own undo.

Turn it on after the install of the commit that holds it, and emit the merge of a unit (nothing emits `unit_merged` yet, `specs/ap/orchestrate.md` R13):

```
jq '.rules[] | select(.name == "deliver-run-on-merge") | .enabled = true' /root/workspace/platforms/lifecycle-platform/deploy/orchestrate-rules.json | ap orchestrate rule
printf '{"id":"unit-merged:<unit>","event_kind":"unit_merged","payload":{"unit":"<unit>"}}' | ap orchestrate emit
ap orchestrate tick
systemctl status ap-deliver.service
ap orchestrate tick
ap orchestrate status | jq '{deliver_run, rule_runs}'
```

Read the outcome in the executions of each tick (`fired` `requested` or `coalesced`, `delivered`, `deliver_requested` `second_pass`, `again` or `retry_<n>`, `deliver_retry`, `skipped` `left_to_timer:<code>`, `effect_failed` with the terminal reason) and, for a terminal end, in the open findings of detector `ap-deliver-run` and the inbox event `deliver_terminal`. Undo: the same `jq` with `.enabled = false` into `ap orchestrate rule`; a delivery already started runs to its end under systemd, the tick then concludes it and asks for nothing more.

## The CLI hooks

`deploy/hooks/` holds the `ap request` hook entries for both coding CLIs: `deploy/hooks/agy.json` (`ap-request`: `PreInvocation` and `Stop`) and `deploy/hooks/claude.json` (`UserPromptSubmit` and `Stop`). `scripts/install-content.sh` merges them into every account's hook file during `install`, reads back every target after writing, and restores every target byte-identical on `rollback`:

- Antigravity targets: `/root/.gemini/config/hooks.json` (`AP_GEMINI_HOOKS_FILE`) and `/root/.agy-accounts/<account>/.gemini/config/hooks.json` (`AP_AGY_ACCOUNTS_DIR`) for each account with an existing `.gemini/config` directory (skipping symlinks already pointing at `/root/.gemini/config/hooks.json`). Only the `ap-request` key is merged so sibling entries such as `herdr` stay byte-identical.
- Claude Code targets: `/root/.claude/settings.json` and the `settings.json` of any other Claude Code account configured in `/etc/agent-platform/policy.json` (`AP_CLAUDE_SETTINGS_FILES`, colon-separated). Only the `hooks` key is merged (preserving `env`, other top-level keys, other event keys, and sibling entries such as `herdr` inside `UserPromptSubmit`/`Stop`).
- Kept copies and security: before editing any hook file, `scripts/install-content.sh` writes `<tarball>.hooks` and `<tarball>.hooks.sha256` with mode `0600` under the `0700` backup directory and reads them back. For a Claude Code `settings.json`, the kept copy holds only the prior value of the `hooks` key (never `env` or the rest of the file) and is never printed. `scripts/install-content.sh rollback-check <tarball>` validates both the tarball and `<tarball>.hooks` without touching any target; a second `install` when all hook keys already match writes no hook file and reports `hooks=same`.
- Override scoping: each hook target takes its host default only when `AP_CONTENT_DST` is unset; when `AP_CONTENT_DST` is set (tests and scratch roots), hook targets default to empty unless explicitly named via `AP_GEMINI_HOOKS_FILE`, `AP_AGY_ACCOUNTS_DIR`, or `AP_CLAUDE_SETTINGS_FILES`. A missing `deploy/hooks/` directory or an empty target set skips the hook step without refusing.
- Drift and read-back: `ap deliver` alone does not see a drifted hook file, because `ap deliver` checks the installed `ap` and `content/SHA256SUMS` and ends `current` without calling `scripts/install-content.sh` when both already match `origin/main`. To check whether a CLI update or manual edit rewrote a hook file, run `bash scripts/install-content.sh check` (prints `same` with exit 0, or `differs <path> <reason>` with exit 1 without printing file contents); the next `scripts/install-content.sh install <commit>` (or the next merge delivery) restores any drifted hook key.
