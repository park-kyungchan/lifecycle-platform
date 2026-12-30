# A browser on the PC that goes out by this host's address

Read this when the user wants his PC's browser to leave by this host's public IP (해외 IP, 프록시, SOCKS, 터널; reading: "foreign IP, proxy, SOCKS, tunnel"): one loopback SSH SOCKS tunnel over the tailnet. It carries traffic only; sign-in and payment stay with the user.

## Preconditions

1. Requested by the user in this task. Keep the Tailscale boundary and SSH host-key checking: never `StrictHostKeyChecking=no`, password prompts, non-loopback binds, or any key not already used for this peer.
2. Check the exit with `curl -s https://ipinfo.io/json` (`country`, `org` only). Tell the user the country, warn that fraud checks notice a data-centre `org` and a card of another country, and promise nothing.
3. Find the PC with `tailscale status`; Windows and WSL are separate loopbacks.
4. Take the SSH user from `hosts` in `/etc/agent-platform/policy.json` or from the user's words, and test it with `ssh -o BatchMode=yes -o ConnectTimeout=8 <user>@<peer> whoami`; never guess or try passwords. If no candidate works, ask once.

## Run

- **The host dials the PC** (the default when you are asked to open it): `ssh -N -R 127.0.0.1:1080 -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o BatchMode=yes <user>@<pc-tailnet-address>` as a managed background task (no `nohup`, `setsid` or `&`; keep its id). When the port is busy, take another and say which. Say at the start that the tunnel lives only as long as the session.
- **The PC dials the host**: `ssh -N -D 127.0.0.1:1080 <user>@<host-tailnet-address>`; it needs sshd on the tailnet and a grant.
- Prove it from the PC: `ssh <user>@<pc> 'curl.exe -s --max-time 15 --socks5-hostname 127.0.0.1:1080 https://ipinfo.io/country'` (`curl` on Linux and macOS) gives the country of this host.
- The browser gets a profile of its own, and the user looks at `https://ipinfo.io` before he signs in. Chrome and Edge: `--user-data-dir=<new dir> --proxy-server="socks5://127.0.0.1:1080"`; Firefox: SOCKS v5 with DNS through the proxy.

## Close

Stop the task at the user's word or at the end of the session, and verify that the port no longer listens on the PC and that the proof fails. Report the country, the direction, the port, how it is stopped and the risks, and no key, token or card data.
