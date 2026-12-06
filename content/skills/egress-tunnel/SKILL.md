---
name: egress-tunnel
description: Use when the user wants the browser on their own PC to leave the internet through this host's public address (해외 IP, 프록시, SOCKS, 터널): choose the direction, open one loopback SOCKS tunnel over the tailnet, prove the exit address from the PC, give the browser flags, and close it.
---

# Egress tunnel

A browser on the user's PC reaches a site as this host does: one SSH SOCKS proxy over the tailnet, bound to the loopback of the PC, closed when the user is done. It moves traffic only; sign-in and payment stay with the user.

## Before opening

1. The user asked for it in this task. The tailnet and its SSH grants are the user's: keep Tailscale boundary and SSH host-key checking (`AGENTS.md` section 5). Never use `StrictHostKeyChecking=no`, a password prompt, a bind other than loopback, or a key you did not find already used for this peer.
2. Exit address: `curl -s https://ipinfo.io/json`; read only `country` and `org`. Tell the user the country. A data-centre `org` can fail a site's fraud checks, and a card country that differs from the address country can be refused: say so and promise nothing.
3. Peers: `tailscale status`. The PC is the peer that runs the browser. A Windows peer and its WSL peer are two machines with two loopbacks: open the tunnel on the one that runs the browser.
4. The SSH user of the PC: the user's words, then the task `STATE.md`, then `<user>@<peer>` forms already in the task directory or repositories (`rg -o '[\w.-]+@<peer>'`), then one `ssh -o BatchMode=yes -o ConnectTimeout=8 <user>@<peer> whoami` per candidate. Never guess users or try passwords; when none works, ask once.

## Two directions

| Direction | Command | Needs |
| --- | --- | --- |
| A: the PC dials this host | on the PC: `ssh -N -D 1080 <user>@<host-tailnet-address>` | this host's sshd listens on its tailnet address (`ss -ltn`) and the grant allows PC to host |
| B: this host dials the PC | here: `ssh -N -R 127.0.0.1:1080 -o ExitOnForwardFailure=yes -o ServerAliveInterval=30 -o BatchMode=yes <user>@<pc-tailnet-address>` | an sshd on the PC and a grant from this host to the PC; the proxy opens on the loopback of the PC |

Use B when the user asks you to open it, else A. A busy port: take another and say which. Bind loopback only: a proxy on `0.0.0.0` is an open proxy.

## Run B

1. Start the command as the CLI's own background task so the user can see and stop it (no `nohup`, `setsid` or `&`); keep its id.
2. Prove it from the PC, not from this host: `ssh <user>@<pc> 'curl.exe -s --max-time 15 --socks5-hostname 127.0.0.1:1080 https://ipinfo.io/country'` (`curl` on Linux and macOS). Expect the country of step 2 above. Another country or no answer means this is not the path: read the task output, change the cause, never retry unchanged.
3. Give the user the browser flags. A separate profile changes none of their settings: Chrome or Edge `--user-data-dir=<new dir> --proxy-server="socks5://127.0.0.1:1080"`; Firefox: SOCKS v5 with proxy DNS. They check `https://ipinfo.io` before they sign in.

## Close

On the user's word, or when the session ends: stop the background task, then read back that the port no longer listens on the PC and that the proof of step 2 fails. The tunnel lives only as long as the session; say so when you open it.

## Report

In Korean per `report`: the country proven, direction, port, how to stop it, and the risks of step 2 above. Print no key, token or card data.
