# Unattended upgrade hour

The drop-in that moves this host's daily unattended upgrade to 04:20 in Korea (19:20 UTC, plus up to 10 minutes). By
default `apt-daily-upgrade.timer` runs at 06:00Z plus up to an hour (15:00 to 16:00 in Korea), during the lesson;
`needrestart` then restarts services by itself (seen on 2026-12-26: `apt-daily-upgrade.service` started at 06:24:00Z,
and two services of the lesson screen were restarted at 06:24:15Z). Unlike the captured copies under `deployments/`,
this file was not captured from the host: the repository's copy is the source, and the Lead installs it on the host
from the merged commit (below). The watch's `drift` (`specs/ap/watch.md` R27) then compares the host file with its
row of `host-artifacts.json`. A change of a value is a change of the copy and of its row's `sha256` in one pull
request, installed again from its merge.

| Copy | Host path | Value |
| --- | --- | --- |
| `apt-daily-upgrade.timer.d/10-night.conf` | `/etc/systemd/system/apt-daily-upgrade.timer.d/10-night.conf` | `OnCalendar=`, `OnCalendar=*-*-* 19:20:00 UTC`, `RandomizedDelaySec=10m` |

The file is those four lines and a final newline, nothing else: a changed byte is a new digest. The blank
`OnCalendar=` clears the vendor timer's 06:00Z schedule before setting 19:20Z.

## Why 19:20Z

19:20Z is 04:20 in Korea (04:20 to 04:30 with `RandomizedDelaySec=10m`), outside every lesson and after the nightly
timers of `deploy/*.timer`: `ap-pg-dump` (17:10Z), `ap-storage-check` (17:40Z), and `ap-live-copy` (18:00Z).
`apt-daily.timer` only downloads and stays unchanged.

## Install and read-back

The Lead, as root, from the merged commit `<merge>`:

```sh
git show <merge>:host/deployments/update-hour/apt-daily-upgrade.timer.d/10-night.conf > <temporary file>
install -D -m 0644 <temporary file> /etc/systemd/system/apt-daily-upgrade.timer.d/10-night.conf
sha256sum /etc/systemd/system/apt-daily-upgrade.timer.d/10-night.conf     # equals the row's sha256
systemctl daemon-reload
systemctl restart apt-daily-upgrade.timer
systemctl list-timers apt-daily-upgrade.timer
```

Install the drop-in before or at the delivery of the merge: from then on the watch reads the row, and a host file
absent or of other bytes opens `drift deployments/update-hour/...`.

## Undo

Remove `/etc/systemd/system/apt-daily-upgrade.timer.d/10-night.conf`, run `systemctl daemon-reload`, and run
`systemctl restart apt-daily-upgrade.timer` (then read back with `systemctl list-timers apt-daily-upgrade.timer`).
Revert the pull request and deliver the revert as well: do not leave a file absent on the host while
`host-artifacts.json` still names it, because the watch opens `drift ... absent` for it.
