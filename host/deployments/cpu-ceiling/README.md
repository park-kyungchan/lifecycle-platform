# CPU ceilings of the slices

The persistent CPU caps of this host's slices. Unlike the other copies under
`deployments/`, these two files were not captured from the host: the repository's copy is the source, and the
Lead installs it on the host from the merged commit (below). The watch's `drift` (`specs/ap/watch.md` R27) then
compares each host file with its row of `host-artifacts.json`. A change of a value is a change of the copy and
of its row's `sha256` in one pull request, installed again from its merge.

| Copy | Host path | Value |
| --- | --- | --- |
| `agents.slice.d/10-ceiling.conf` | `/etc/systemd/system/agents.slice.d/10-ceiling.conf` | `CPUQuota=120%` |
| `system.slice.d/10-ceiling.conf` | `/etc/systemd/system/system.slice.d/10-ceiling.conf` | `CPUQuota=100%` |

Each file is the two lines `[Slice]` and its `CPUQuota=` line, nothing else: a changed byte is a new digest.

## The budget

Systemd counts `CPUQuota` in per cent of one CPU; the host's two vCPUs are 200 %. The policy's `quota.busy_limit` is
90, i.e. 180 % of one CPU:

- `agents.slice` 120 % + `system.slice` 100 % = 220 %, which exceeds 180 % for a while. This temporary overcommit is
  accepted under decision `lcv-d10-store-cpu-20261222`. PostgreSQL (`ap-pg`) has run in `system.slice` since
  2026-12-19, and a 40 % ceiling throttled about 9 % of scheduling periods. Measured on 2026-12-22 with eight calls
  each, `ont fn sql_work_brief` median dropped from about 700 ms at 40 % to about 100 ms at 100 %, and
  `ap status --brief` took 8.5 s at 40 % against 3.6 s at 120 %. Under contention, `agents.slice` has the lower
  `CPUWeight` (30 against systemd's default 100 in `system.slice`), so the store and system services keep priority.
  `agents.slice` stays at 120 % for now and will drop to 80 % when the release is no longer compiled on this host
  (pull request 970), bringing the sum back to 180 %.
- In `agents.slice` (`Slice=agents.slice` in `deploy/`): `ap-deliver.service`, `ont-backup.service`,
  `ap-measure-sessions.service`, `ap-storage-check.service`, `ap-restore-drill.service`,
  `ap-disk-series.service`, and every run `ap work` starts (a transient unit of the policy's `work.slice`).
- In `system.slice`, under its 100 %: `ap-pg` (PostgreSQL), `ap-work.service` (timer disabled), `ap-watch.service`
  (`deploy/ap-work.service:11`, `deploy/ap-watch.service:11`: no `Slice=`) and `ont-serve.service` (disabled, no `Slice=`).
- `ap work` starts a `ready` unit only while the busy share of all CPUs is at or under `busy_limit` and
  `busy_limit` x CPUs - outside >= `floor` (`specs/ap/work.md` R13), with at most `work.slots` 4 units in flight.
- `quota.ceiling` 120 equals the `agents.slice` drop-in. No running code sets the slice's quota at runtime: the
  turn of `ap quota` (with `ap-quota.service` and `ap-quota.timer`) is retired, so these drop-ins are the only
  setting of both slices' `CPUQuota`.

## Install and read-back

The Lead, as root, from the merged commit `<merge>` (in delivery's clone or any clone holding it):

1. The policy (`busy_limit` 90, `ceiling` 120, `work.slots` 4) arrives by delivery, or by
   `host/scripts/install-etc.sh install <merge>`.
2. Each drop-in, for `<s>` of `agents` and `system`:

   ```sh
   git show <merge>:host/deployments/cpu-ceiling/<s>.slice.d/10-ceiling.conf > <temporary file>
   install -D -m 0644 <temporary file> /etc/systemd/system/<s>.slice.d/10-ceiling.conf
   sha256sum /etc/systemd/system/<s>.slice.d/10-ceiling.conf     # equals the row's sha256
   ```

3. `systemctl daemon-reload`, then read back:

   ```sh
   systemctl show -p CPUQuotaPerSecUSec agents.slice     # CPUQuotaPerSecUSec=1.200000s
   systemctl show -p CPUQuotaPerSecUSec system.slice     # CPUQuotaPerSecUSec=1s
   ```

Install the drop-ins before or at the delivery of the merge: from then on the watch reads the rows, and a host
file absent or of other bytes opens `drift deployments/cpu-ceiling/...`. The next watch pass opens no finding of
that signature.

## The interim hand drop-ins

Before this record, three drop-ins were written on the host by hand (step 0):

- `/etc/systemd/system/agents.slice.d/10-ceiling.conf` at 120: the same path as the recorded copy, so the
  install above replaces it with the recorded bytes.
- `/etc/systemd/system/ap-work.service.d/60-user-cpu-limit.conf`
- `/etc/systemd/system/ap-watch.service.d/60-user-cpu-limit.conf`

They stay until the read-back above and a watch pass without `drift` are read. Then the two service drop-ins
are the Lead's to remove (`rm` both, `systemctl daemon-reload`): the cap of `system.slice` bounds both services.
This record removes none of them.

## Undo

To undo this change, revert the pull request so both the recorded files and their rows in `host-artifacts.json`
return to the previous commit, then install the earlier recorded files from the reverting merge `<revert>` (or
the earlier commit), reload systemd, and read both quotas back. Do not remove files that `host-artifacts.json`
still names, because the watch opens `drift deployments/cpu-ceiling/... absent` for them.

```sh
for s in agents system; do
  git show <revert>:host/deployments/cpu-ceiling/${s}.slice.d/10-ceiling.conf > <temporary file>
  install -D -m 0644 <temporary file> /etc/systemd/system/${s}.slice.d/10-ceiling.conf
  sha256sum /etc/systemd/system/${s}.slice.d/10-ceiling.conf     # equals the row's sha256
done
systemctl daemon-reload
systemctl show -p CPUQuotaPerSecUSec agents.slice     # CPUQuotaPerSecUSec=1.200000s
systemctl show -p CPUQuotaPerSecUSec system.slice     # CPUQuotaPerSecUSec=400ms
```

The next watch pass opens no `drift` finding for `deployments/cpu-ceiling/...`.
