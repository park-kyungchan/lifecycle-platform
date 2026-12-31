# Narrowing drop-in for `line-gateway`

This drop-in narrows the public `line-gateway.service` so a compromised handler or public request cannot reach host credentials, host keys, platform stores, raw block devices, local daemon sockets (including PID 1's `/run/systemd/private`), or internal networks. Like `host/deployments/cpu-ceiling/`, the repository's copy is the source, installed by the Lead from the merged commit and watched by `ap watch` `drift` through `host/deployments/host-artifacts.json` (`specs/ap/watch.md` R27).

| Copy | Host path |
| --- | --- |
| `narrow.conf` | `/etc/systemd/system/line-gateway.service.d/narrow.conf` |

The base unit `/etc/systemd/system/line-gateway.service` already sets `NoNewPrivileges=yes`, `ProtectSystem=strict`, `StateDirectory=line-gateway` (`/var/lib/line-gateway`), `RuntimeDirectory=line-gateway` (`/run/line-gateway`), `ReadWritePaths=/var/lib/line-gateway /run/line-gateway`, and `WorkingDirectory=/root/workspace/tools/line-gateway`. PID 1 reads `EnvironmentFile=/etc/line-gateway/env` before entering the mount namespace. Inbound webhooks and media fetches arrive over the Unix socket `/run/line-gateway/gateway.sock`, which is unaffected by IP filters; outbound requests reach `https://api.line.me` and `https://api-data.line.me`.

## What each group hides and why

- **Home, runtime, state, shared memory, and temporary trees (`ProtectHome=tmpfs`, `PrivateTmp=yes`, `TemporaryFileSystem=/run:ro /var/lib:ro /dev/shm:mode=1777`, `BindReadOnlyPaths=/root/workspace/tools/line-gateway /run/systemd/resolve/stub-resolv.conf`):**
  - Replaces `/home`, `/root`, and `/run/user` with an empty tmpfs so SSH keys, CLI sign-ins, agent accounts, and workspace checkouts are hidden, and binds only the gateway's own directory back read-only so `bun` can read `index.ts` and `node_modules` without altering them.
  - Isolates `/tmp`, `/var/tmp`, and `/dev/shm` from host temporary files and host shared-memory archives (`ap-archive.*`).
  - Replaces `/run` (and `/var/run`, which symlinks to `/run`) with an empty read-only tmpfs, binding back only `/run/systemd/resolve/stub-resolv.conf` read-only (for `/etc/resolv.conf` -> `127.0.0.53`) while the base unit's `RuntimeDirectory=line-gateway` and `ReadWritePaths=` bind back `/run/line-gateway` read-write. Because `/run` is allowlisted rather than denylisted, PID 1's `/run/systemd/private`, Docker, containerd, Tailscale, D-Bus, udev, LXD, PostgreSQL, door, and other daemon sockets are all absent—including sockets created or recreated after `line-gateway` starts.
  - Replaces `/var/lib` with an empty read-only tmpfs while the base unit's `StateDirectory=line-gateway` and `ReadWritePaths=` bind back only `/var/lib/line-gateway` read-write. This hides `/var/lib/tailscale` (node identity state and any sibling backups), `/var/lib/agent-platform`, `/var/lib/ontology-platform`, Docker/containerd state, and all other host service state directories.
- **Devices and kernel interfaces (`PrivateDevices=yes`, `ProtectKernelTunables=yes`, `ProtectKernelModules=yes`, `ProtectKernelLogs=yes`, `ProtectControlGroups=yes`):**
  - Replaces `/dev` with a minimal private tree containing only pseudo-devices (`/dev/null`, `/dev/zero`, `/dev/full`, `/dev/random`, `/dev/urandom`, `/dev/tty`, `/dev/pts`) and enforces `DevicePolicy=closed` in cgroups, preventing uid 0 from opening raw block devices such as `/dev/sda1` to read hidden filesystems directly from disk.
  - Makes `/proc/sys`, `/sys`, kernel logs, kernel modules, and `/sys/fs/cgroup` read-only or inaccessible.
- **Process visibility (`ProtectProc=ptraceable`, `PrivateUsers=yes`):** both are needed to hide other processes' `/proc/<pid>/cmdline` (prompts from `scripts/ap-adhoc-run` and `agy` stages) from the gateway, which runs as uid 0 without capabilities. A stage of `ap run` lives in a user namespace made by uid 0 (`bwrap --unshare-user`), so uid 0 in the parent namespace still has all rights over it even without capabilities; `PrivateUsers=yes` puts the gateway in a user namespace of its own (and do **not** use `ProtectProc=invisible`, since the kernel excepts group 0). Measured on this host at 22:11Z while sandboxed `ap run` stages ran (transient units without capabilities, `NoNewPrivileges=yes`): none saw 225 processes, read 141 command lines, and 16 long `agy` ones (whole prompts); `ProtectProc=ptraceable` alone saw 42, read 41, and 12 long `agy` ones; both saw 1, read 1, and 0 long ones.
- **Host credentials, host keys, and backups (`InaccessiblePaths=`):** makes `/etc/agent-platform`, `/etc/ssh` (SSH host private keys `ssh_host_{rsa,ecdsa,ed25519}_key`), `/etc/shadow` (`-/etc/shadow-`), `/etc/gshadow` (`-/etc/gshadow-`), `-/etc/ssl/private`, `-/etc/credstore`, `-/etc/credstore.encrypted`, `-/etc/education-platform`, `-/etc/phone-agent`, `-/etc/host-firewall.d`, `-/etc/traefik`, `-/var/backups`, and `-/opt` empty and inaccessible so uid 0 cannot read host keys or backups even without capabilities.
- **Capabilities (`CapabilityBoundingSet=`, `AmbientCapabilities=`):** drops every Linux capability so the root UID that owns `/var/lib/line-gateway` and `/run/line-gateway` cannot bypass file permissions (`CAP_DAC_OVERRIDE`, `CAP_DAC_READ_SEARCH`), open raw sockets, or alter namespaces.
- **Internal network addresses (`IPAddressDeny=`, `IPAddressAllow=127.0.0.53/32`):** blocks loopback (`127.0.0.0/8`, `::1/128`), link-local (`169.254.0.0/16`, `fe80::/10`), tailnet (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`), and private container bridge networks (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`) while keeping `127.0.0.53/32` open for the local `systemd-resolved` DNS stub and leaving public LINE endpoints reachable.

`AGENT_HANDLER_CMD` is currently unused (commented out in `/etc/line-gateway/env`). If it is enabled later with a command under `/root` (outside `/root/workspace/tools/line-gateway`) or `/opt`, that path will not be visible under this drop-in unless explicitly bound read-only or moved to a readable system path.

## Install

The Lead installs the drop-in as root from the merged commit `<merge>`, before or at the delivery of that merge so `ap watch` opens no `drift` finding:

```sh
tmp=$(mktemp)
git show <merge>:host/deployments/line-gateway/narrow.conf > "$tmp"
install -D -m 0644 "$tmp" /etc/systemd/system/line-gateway.service.d/narrow.conf
rm -f "$tmp"
sha256sum /etc/systemd/system/line-gateway.service.d/narrow.conf   # equals the row's sha256
systemctl daemon-reload
systemctl restart line-gateway
```

## Read-back

Verify that the running process sees zero host credential files, cannot see `/dev/sda1`, `/run/systemd/private`, `/var/lib/tailscale`, or SSH host keys, holds zero capabilities, has the drop-in active, and continues to serve `/run/line-gateway/gateway.sock`:

```sh
ls /proc/$(systemctl show -p MainPID --value line-gateway)/root/etc/agent-platform/credentials | wc -l
# expected: 0

pid=$(systemctl show -p MainPID --value line-gateway)
ls /proc/"$pid"/root/dev/sda1 /proc/"$pid"/root/run/systemd/private /proc/"$pid"/root/var/lib/tailscale /proc/"$pid"/root/etc/ssh/ssh_host_ed25519_key 2>&1
# expected: No such file or directory for all four

grep -E '^Cap(Eff|Prm|Bnd|Amb):' /proc/"$pid"/status
# expected: all four masks are 0000000000000000

cat /proc/"$pid"/uid_map
# expected: 0 0 1

systemctl show -p ActiveState,DropInPaths,ProtectHome,ProtectProc,PrivateUsers,PrivateDevices,DevicePolicy,TemporaryFileSystem,BindReadOnlyPaths,InaccessiblePaths,CapabilityBoundingSet,IPAddressDeny,IPAddressAllow line-gateway

# Measure /proc visibility with a transient unit without capabilities (expect 1 process, not ~225):
systemd-run --wait --pipe --collect -p CapabilityBoundingSet= -p NoNewPrivileges=yes -p ProtectProc=ptraceable -p PrivateUsers=yes sh -c 'procs=$(ls -d /proc/[0-9]* | wc -l); cmds=$(for f in /proc/[0-9]*/cmdline; do [ -r "$f" ] && tr "\0" " " < "$f" >/dev/null 2>&1 && echo x; done | wc -l); echo "procs=$procs cmds=$cmds"'
```

Confirm live operation by verifying that one inbound message arrives and one picture opens.

## Undo

To undo only the latest narrowing change while keeping the rest of the drop-in, install the previous commit's `narrow.conf` over `/etc/systemd/system/line-gateway.service.d/narrow.conf`, run `systemctl daemon-reload`, and run `systemctl restart line-gateway`. To remove the entire drop-in and restart the service immediately if a message or media fetch fails:

```sh
rm -f /etc/systemd/system/line-gateway.service.d/narrow.conf
systemctl daemon-reload
systemctl restart line-gateway
```

To keep `ap watch` clean after rolling back, revert the pull request that added the `deployments/line-gateway/narrow.conf` row to `host/deployments/host-artifacts.json`; otherwise `drift` reports `drift deployments/line-gateway/narrow.conf absent`.
