# CPU ceilings of the slices

The persistent CPU caps of this host's slices. Unlike the other copies under
`deployments/`, these files were not captured from the host: the repository's copy is the source, and the
Lead installs it on the host from the merged commit (below). The watch's `drift` (`specs/ap/watch.md` R27) then
compares each host file with its row of `host-artifacts.json`. A change of a value is a change of the copy and
of its row's `sha256` in one pull request, installed again from its merge.

| Copy | Host path | Value |
| --- | --- | --- |
| `agents.slice.d/10-ceiling.conf` | `/etc/systemd/system/agents.slice.d/10-ceiling.conf` | `CPUQuota=25%` |
| `lanes.slice.d/10-ceiling.conf` | `/etc/systemd/system/lanes.slice.d/10-ceiling.conf` | `CPUQuota=55%`, `CPUWeight=20` |
| `user-0.slice.d/10-ceiling.conf` | `/etc/systemd/system/user-0.slice.d/10-ceiling.conf` | `CPUQuota=80%` |
| `system.slice.d/10-ceiling.conf` | `/etc/systemd/system/system.slice.d/10-ceiling.conf` | `CPUQuota=100%` |
| `night.slice.d/10-ceiling.conf` | `/etc/systemd/system/night.slice.d/10-ceiling.conf` | `CPUQuota=50%`, `CPUWeight=idle`, `MemoryHigh=2G`, `MemoryMax=3G` |

Each file is the line `[Slice]` and its setting lines, nothing else: a changed byte is a new digest.

## The budget

Systemd counts `CPUQuota` in per cent of one CPU; the host's two vCPUs are 200 %. The policy's `quota.busy_limit` is
90, i.e. 180 % of one CPU:

- `user-0.slice` 80 % (root's logins and the Lead's sessions) + `lanes.slice` 55 % (the workers a Lead starts) +
  `agents.slice` 25 % (the timers and the stages of `ap run`) = 160 %. That leaves 20 % for `system.slice`, whose mean
  use was 11 % over the 13 hours before 2026-12-24T17:00Z (5,600 of 49,800 seconds), so that the usual sum stays under
  180 %. Why: the host's provider throttles the host when its processors stay busy (steal was 16 % that day). On
  2026-12-26 at 06:02Z the two shares were swapped to `agents.slice` 55 % and `lanes.slice` 25 % (merged as #1142)
  because `agents.slice` was throttled in 70 % of its periods (`nr_throttled` 674,990 of `nr_periods` 967,093, read
  2026-12-26T05:12Z) while `lanes.slice` was almost unused. That left no idle processor on the host and was taken back
  on the host at 06:05:17Z: over 30 s `user.slice` used 72 % of one CPU, `system.slice` 66 %, `agents.slice` 54 %, and
  host idle was 0 %; after the way back idle was 14 %. The share that `lanes.slice` does not use is the reserve that
  keeps the host under the owner's limit.
- `system.slice` keeps 100 %: PostgreSQL (`ap-pg`) and `ssh.service` run there and are not to wait for the others.
  The three ceilings and that one add to 260 %, so the sum is a budget and not a bound: a database trial in
  `system.slice` can still fill a processor, and such trials belong on the PC. At 100 % the slice was still throttled in
  2 % of its periods.
- `night.slice` keeps `CPUQuota=50%`, `CPUWeight=idle`, `MemoryHigh=2G`, `MemoryMax=3G`: it holds the four nightly
  heavy jobs (`ap-disk-series.service`, `ap-pg-dump.service`, `ap-storage-check.service`, `ap-live-copy.service`), which
  run from 15Z to 21Z (midnight to six in Korea), and `ap-measure-sessions.service`, the one job that runs every four
  hours, day and night (`MemoryMax=2600M` so it alone cannot fill the slice's 3G, `TimeoutStartSec=5400`, no
  `CPUQuota=` of its own). Its weight gives way to every other slice. `user-0.slice`, `lanes.slice`, `agents.slice`
  and the usual use of `system.slice` stay at 180 per cent; the sum with `night.slice` (310 % with `system.slice` at
  100 %) is over that, kept down by the hour for the four nightly jobs and by `CPUWeight=idle` for the sessions pass.
- In `agents.slice` (`Slice=agents.slice` in `deploy/`): `ap-bypass-audit.service`, `ap-credit-feed.service`,
  `ap-deliver.service`, `ap-load-series.service`, `ap-merge.service`,
  `ap-merge@.service`, `ap-pc-memory.service`, `ap-pg-dump-hot.service`, `ap-pupil-terms.service`,
  `ap-restore-drill.service`, `ap-restore-drill-academy.service`, `ont-backup.service`, `ont-backup-academy.service`,
  and transient stage units placed under the policy's `work.slice`.
- In `system.slice`, under its 100 % (no `Slice=` in `deploy/`): `ap-pg.service` (PostgreSQL),
  `ap-dashboard-feed.service`, `ap-door.service`, `ap-quota-feed.service`, `ap-record-triage.service`,
  `ap-watch-settings.service`, `ap-watch.service` (`deploy/ap-watch.service:13`: no `Slice=`), and `ont-serve.service`.
- `quota.ceiling` 25 equals the `agents.slice` drop-in. No running code sets the slice's quota at runtime: the
  turn of `ap quota` (with `ap-quota.service` and `ap-quota.timer`) is retired, so these drop-ins are the only
  setting of both slices' `CPUQuota`.

## Install and read-back

The Lead, as root, from the merged commit `<merge>` (in delivery's clone or any clone holding it):

1. The policy (`busy_limit` 90, `ceiling` 25) arrives by delivery, or by
   `host/scripts/install-etc.sh install <merge>`.
2. Each drop-in, for `<s>` of `agents`, `lanes`, `user-0`, `system` and `night`:

   ```sh
   git show <merge>:host/deployments/cpu-ceiling/<s>.slice.d/10-ceiling.conf > <temporary file>
   install -D -m 0644 <temporary file> /etc/systemd/system/<s>.slice.d/10-ceiling.conf
   sha256sum /etc/systemd/system/<s>.slice.d/10-ceiling.conf     # equals the row's sha256
   ```

3. `systemctl daemon-reload`, then read back:

   ```sh
   systemctl show -p CPUQuotaPerSecUSec agents.slice lanes.slice user-0.slice     # 250ms, 550ms, 800ms
   systemctl show -p CPUQuotaPerSecUSec system.slice     # CPUQuotaPerSecUSec=1s
   systemctl show -p CPUQuotaPerSecUSec,CPUWeight,MemoryHigh,MemoryMax night.slice     # 500ms, idle (1), 2147483648, 3221225472
   ```

The ceilings set by hand on 2026-12-24 (`systemctl set-property --runtime`) lie in `/run/systemd/system.control/` and win
over these files until the next boot. After the read-back of the files, the Lead removes the `50-CPUQuota.conf` and
`50-CPUWeight.conf` of the three slices there, reloads systemd and reads the values again.

Install the drop-ins before or at the delivery of the merge: from then on the watch reads the rows, and a host
file absent or of other bytes opens `drift deployments/cpu-ceiling/...`. The next watch pass opens no finding of
that signature.

## The interim hand drop-ins

Before this record, interim drop-ins were written on the host by hand (step 0):

- `/etc/systemd/system/agents.slice.d/10-ceiling.conf` at 120: the same path as the recorded copy, so the
  install above replaces it with the recorded bytes.
- `/etc/systemd/system/ap-watch.service.d/60-user-cpu-limit.conf` (and the retired dispatch service's matching drop-in)

They stay until the read-back above and a watch pass without `drift` are read. Then the two service drop-ins
are the Lead's to remove (`rm` both, `systemctl daemon-reload`): the cap of `system.slice` bounds both services.
This record removes none of them.

## Undo

Revert the pull request and deliver the revert, so that `ap`, the policy, the recorded files and their rows return to the
previous commit together: an `ap` from before `hosts.pc.max_authors` refuses a policy that holds it (`policy_invalid`), and a
rollback of `ap` alone leaves the policy as it is (`specs/ap/check.md` R16). For `agents` and
`system`, install the earlier file from the reverting merge as above. `lanes`, `user-0` and `night` have no earlier file: remove
`/etc/systemd/system/<s>.slice.d/10-ceiling.conf` for them. Then `systemctl daemon-reload` and read the quotas back. Do
not remove a file that `host-artifacts.json` still names, because the watch opens `drift ... absent` for it.
