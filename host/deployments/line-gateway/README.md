# Narrowing drop-in for `line-gateway`

This drop-in narrows the public `line-gateway.service` so a compromised handler or public request cannot reach host credentials, platform stores, local daemon sockets, or internal networks. Like `host/deployments/cpu-ceiling/`, the repository's copy is the source, installed by the Lead from the merged commit and watched by `ap watch` `drift` through `host/deployments/host-artifacts.json` (`specs/ap/watch.md` R27).

| Copy | Host path |
| --- | --- |
| `narrow.conf` | `/etc/systemd/system/line-gateway.service.d/narrow.conf` |

The base unit `/etc/systemd/system/line-gateway.service` already sets `NoNewPrivileges=yes`, `ProtectSystem=strict`, `StateDirectory=line-gateway` (`/var/lib/line-gateway`), `RuntimeDirectory=line-gateway` (`/run/line-gateway`), and `WorkingDirectory=/root/workspace/tools/line-gateway`. PID 1 reads `EnvironmentFile=/etc/line-gateway/env` before entering the mount namespace. Inbound webhooks and media fetches arrive over the Unix socket `/run/line-gateway/gateway.sock`, which is unaffected by IP filters; outbound requests reach `https://api.line.me` and `https://api-data.line.me`.

## What each group hides and why

- **Home and temporary directories (`ProtectHome=tmpfs`, `BindReadOnlyPaths=/root/workspace/tools/line-gateway`, `PrivateTmp=yes`):** replaces `/home`, `/root`, and `/run/user` with an empty tmpfs so SSH keys, CLI sign-ins, agent accounts, and workspace checkouts are hidden, binds only the gateway's own directory back read-only so `bun` can read `index.ts` and `node_modules` without altering them, and isolates `/tmp` and `/var/tmp` from host temporary files.
- **Host credentials, stores, and control sockets (`InaccessiblePaths=`):** makes `/etc/agent-platform`, `/var/lib/agent-platform`, and `/var/lib/ontology-platform` empty and inaccessible, and hides the Docker (`-/run/docker.sock`, `-/run/docker`, which also covers `/var/run/docker.sock`), containerd (`-/run/containerd`), Tailscale (`-/run/tailscale`), D-Bus (`-/run/dbus`), door (`-/run/ap-door`), and PostgreSQL (`-/run/ap-pg`) sockets. Runtime socket paths use `-` so the unit still starts when an optional daemon is absent.
- **Capabilities (`CapabilityBoundingSet=`, `AmbientCapabilities=`):** drops every Linux capability so the root UID that owns `/var/lib/line-gateway` and `/run/line-gateway` cannot bypass file permissions (`CAP_DAC_OVERRIDE`, `CAP_DAC_READ_SEARCH`), open raw sockets, or alter namespaces.
- **Internal network addresses (`IPAddressDeny=`, `IPAddressAllow=127.0.0.53/32`):** blocks loopback (`127.0.0.0/8`, `::1/128`), link-local (`169.254.0.0/16`, `fe80::/10`), tailnet (`100.64.0.0/10`, `fd7a:115c:a1e0::/48`), and private container bridge networks (`10.0.0.0/8`, `172.16.0.0/12`, `192.168.0.0/16`) while keeping `127.0.0.53/32` open for the local `systemd-resolved` DNS stub and leaving public LINE endpoints reachable.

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

Verify that the running process sees zero host credential files, holds zero capabilities, has the drop-in active, and continues to serve `/run/line-gateway/gateway.sock`:

```sh
ls /proc/$(systemctl show -p MainPID --value line-gateway)/root/etc/agent-platform/credentials | wc -l
# expected: 0

grep -E '^Cap(Eff|Prm|Bnd|Amb):' /proc/$(systemctl show -p MainPID --value line-gateway)/status
# expected: all four masks are 0000000000000000

systemctl show -p ActiveState,DropInPaths,ProtectHome,BindReadOnlyPaths,InaccessiblePaths,CapabilityBoundingSet,IPAddressDeny,IPAddressAllow line-gateway
```

Confirm live operation by verifying that one inbound message arrives and one picture opens.

## Undo

Remove the drop-in and restart the service immediately if a message or media fetch fails:

```sh
rm -f /etc/systemd/system/line-gateway.service.d/narrow.conf
systemctl daemon-reload
systemctl restart line-gateway
```

To keep `ap watch` clean after rolling back, revert the pull request that added the `deployments/line-gateway/narrow.conf` row to `host/deployments/host-artifacts.json`; otherwise `drift` reports `drift deployments/line-gateway/narrow.conf absent`.
