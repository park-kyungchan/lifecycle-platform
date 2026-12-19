# Host firewall sources

Byte-identical copy of `/etc/host-firewall.nft`, updated on 2026-12-19 from the hardened live host (`act-rq-85b39c6b8942e9438e160edd215a067e`; original public-`eth0` order: `act-rq-966eb833...`, 2026-11-22). Real tailnet IPv4/IPv6 addresses live exclusively outside this public repository in host-local `/etc/host-firewall.d/tailnet.nft` (`0600 root:root`), so both `ci/check-host.py` and `ap-watch` `drift` (R27) match byte-for-byte with zero leaked topology. Tracking does not authorize installation.

| Source | Host path |
| --- | --- |
| `host-firewall.nft` | `/etc/host-firewall.nft` |
| `host-firewall.service` | `/etc/systemd/system/host-firewall.service` |

Host-local `/etc/host-firewall.d/tailnet.nft` defines six `nftables` variables:

- `untrusted_nodes_v4` / `untrusted_nodes_v6`: set of untrusted worker & GCP PDF VM addresses blocked from initiating `:22`.
- `wsl_ssh_v4` / `wsl_ssh_v6`: shared-netns owner WSL2 address rate-limited on `:22`.
- `ont_serve_allow_v4` / `ont_serve_allow_v6`: set containing only the owner Windows PC and Android phone allowed on `tailscale0` `:7432`.

What the files set:

- The table `inet hostfw` hooks `input` before the default filter priority, with policy accept.
- On `tailscale0`:
  - `:22` (sshd): new connections from `$untrusted_nodes_v4` / `$untrusted_nodes_v6`
    (`untrusted-nodes-no-ssh`, `untrusted-nodes-no-ssh6`) are dropped.
    IPv6 rules are defense-in-depth (current `sshd` listens on IPv4 only).
  - `:22` (sshd): new connections from `$wsl_ssh_v4` / `$wsl_ssh_v6`
    (`wsl-ssh-ratelimit`, `wsl-ssh-ratelimit6`) are rate-limited to
    `<= 4/minute burst 4` packets to mitigate TOTP brute-force (with
    `maxauthtries 3`, ~12 attempts/min sustained) while `sshd` enforces PAM
    Password+TOTP MFA.
  - `:7432` (`ont serve`): fail-closed allowlist **on `tailscale0`**
    (`ont-serve-allowlist-only`, `ont-serve-allowlist-only6`) — only
    `$ont_serve_allow_v4` / `$ont_serve_allow_v6` may initiate new connections on
    `tailscale0`; every other tailnet IP drops automatically. The shared-netns
    WSL2 IP is intentionally excluded so co-resident worker accounts cannot
    reach `:7432`. Non-`tailscale0` interfaces (such as `docker0`) still match
    `iifname != "eth0" accept`.
  - Note: `tailscale serve` (`:443`) terminates in `tailscaled` userspace netstack
    before kernel `tailscale0`, so it is governed by Tailscale ACLs and host controls.
- On `eth0` (the public interface) only replies to the host's own connections
  (`ct state established,related`), ICMP and UDP 41641 (Tailscale) are admitted;
  invalid packets and everything else are dropped.
- All other traffic on non-`eth0` interfaces passes (`iifname != "eth0" accept`).
- The unit `host-firewall.service` loads the table at boot (`nft -f /etc/host-firewall.nft`,
  before `network-online.target` and `tailscaled.service`); stopping it deletes the table.

Undo on host: `cp /etc/host-firewall.nft.bak-20261219 /etc/host-firewall.nft && nft -f /etc/host-firewall.nft` (or `cp /etc/host-firewall.nft.bak-20261219-inline /etc/host-firewall.nft && nft -f /etc/host-firewall.nft` to restore the pre-split inline ruleset).

The login path and this firewall change only by the user's procedure in `host/README.md` ("The login path").
