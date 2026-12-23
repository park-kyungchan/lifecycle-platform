---
name: egress-tunnel
description: "PC browser exiting via this host's public IP (해외 IP, 프록시, SOCKS, 터널): one loopback SOCKS tunnel over the tailnet, exit check from the PC, browser flags, close."
---

# Egress tunnel

Loopback SSH SOCKS proxy over Tailscale so the PC browser exits via this host's public IP. Traffic only; sign-in/payment stay with user.

## Preconditions

1. Requested by user in this task. Keep the Tailscale boundary and SSH host-key checking: never `StrictHostKeyChecking=no`, password prompts, non-loopback binds, or any key not already used for this peer.
2. Check exit via `curl -s https://ipinfo.io/json` (`country`, `org` only); tell the user the country, warn about data-centre `org` fraud checks and mismatched card countries, and promise nothing.
3. Find PC browser peer via `tailscale status` (Windows vs WSL are separate loopbacks).
4. Take the SSH user from `hosts` in `/etc/agent-platform/policy.json` or from the user's words, tested via `ssh -o BatchMode=yes -o ConnectTimeout=8 <user>@<peer> whoami`; never guess or try passwords; if no candidate works, ask once.

## Directions & run

- **A (PC dials host)**: `ssh -N -D 127.0.0.1:1080 <user>@<host-tailnet-address>` (needs host sshd on tailnet + grant).
- **B (host dials PC, default if asked to open)**: `ssh -N -R 127.0.0.1:1080 -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o BatchMode=yes <user>@<pc-tailnet-address>` as a managed background task (no `nohup`/`setsid`/`&`; keep task id). Busy port: pick another and say which; say at open that the tunnel lives only for the session.
- Verify from PC: `ssh <user>@<pc> 'curl.exe -s --max-time 15 --socks5-hostname 127.0.0.1:1080 https://ipinfo.io/country'` (`curl` on Linux/macOS) matches host country (else read task output, change cause, never retry unchanged).
- Browser flags (separate profile; user checks `https://ipinfo.io` before sign-in): Chrome/Edge `--user-data-dir=<new dir> --proxy-server="socks5://127.0.0.1:1080"`; Firefox SOCKS v5 + proxy DNS.

## Close & report

Stop task on user word or session end; verify the port no longer listens on the PC and proof fails. Report in Korean (`report`): proven country, direction, port, stop method, risks; zero keys/tokens/card data.
