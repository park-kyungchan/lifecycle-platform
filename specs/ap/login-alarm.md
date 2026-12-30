# Login alarm: notify the owner of root logins, auth file changes, and tailnet changes

Purpose: `scripts/ap-login-alarm`, run every five minutes by `deploy/ap-login-alarm.timer`, mails the owner in Korean through the Hostinger Mail MCP server whenever a root or SSH login, failed login, authentication file change, or tailnet membership/lock-key change occurs.

## Requirements

- R1: Sources.
  Each run reads: (a) the systemd journal (`journalctl --all -o json`) for `sshd`, `sshd-session`, and `login` entries after the saved cursor;
  only entries with `_UID` equal to `0` count as logins or failures (other accounts with those tags become one summary line, `"다른 계정 기록"`).
  An entry whose `MESSAGE` is null/non-text or whose `__REALTIME_TIMESTAMP` cannot be read becomes one summary line (`"읽을 수 없는 기록"`), marks an error, and the rest goes on;
  an accepted login with an unreadable time is still mailed under `"처음 보는 접속"` with `"시간 알 수 없음"`.
  SSH source is the last `from <ip>` followed by `port N` or end of line (or `not allowed` on `User ... not allowed`), validated as an IP address (`unknown` otherwise, never matching a forged user name).
  Console `ROOT LOGIN`, `FAILED LOGIN`, and `TOO MANY LOGIN TRIES` match case-insensitively with quotes stripped (`from` host when present, unparseable `ROOT LOGIN` as `unknown`, never known).
  SSH failures (`error: PAM: Authentication failure`, `Failed ...`, `Invalid user`, `error: maximum authentication attempts exceeded`, `User ... not allowed`) group by `_PID`: `error: PAM: Authentication failure` and `Failed` count as the higher of the two numbers, while the others count only when that `_PID` has neither.
  (b) SHA-256 digests of `/etc/passwd`, `/root/.ssh/authorized_keys`, `/etc/pam.d/login`, `/etc/pam.d/sshd`, and `/etc/sudoers`, plus an HMAC-SHA256 of `/etc/shadow` using a 32-byte random key stored in `<state-dir>/shadow.key` (mode `0600`);
  and (c) `tailscale status --json` (excluding `tag:ingress` nodes) and `tailscale lock status --json` (`Enabled` and `TrustedKeys`).
- R2: State and first run.
  State lives in `/var/lib/agent-platform/login-alarm/state.json` (mode `0600`, written atomically by rename).
  The first run records the current state only after sending `"감시를 시작했습니다"`.
  Later runs advance the cursor and state only for sources that succeeded, and only after the mail is accepted or there is nothing to report.
  Persistent partial failures (unreadable watched file, unnamed tailnet node, failing `tailscale status`/`lock`) are recorded under `issues` in `state.json` so each is mailed once and cleared on recovery.
  A journal rotated past the saved cursor emits `"기록이 비었습니다"`.
- R3: Mail and formatting.
  At most one mail is sent per run over HTTPS JSON-RPC to `https://mcp.mail.hostinger.com/mcp` (supporting `text/event-stream` responses and keeping `Mcp-Session-Id`).
  A tool call succeeds only when `isError` is false and the parsed JSON `status` is an exact integer from `200` to `299` (missing, string, boolean, or other values fail and leave state and cursor unchanged).
  Config (`/root/.config/hostinger-mail/config.json` by default) and `token_file` are read with `O_NOFOLLOW` and accepted only when owned by root with mode `0600` (no group/other bits).
  Accepted logins whose source is in `known_sources` appear under `"평소 기기"`; all other events appear above it under `"처음 보는 접속"`.
- R4: Failure and confidentiality.
  Any missing/unreadable/malformed/non-private config, token, state, shadow key, journal, file, tailscale output, or mail send exits `1` (so `ap watch` opens `failed ap-login-alarm.service`).
  Partial errors (unreadable journal entry, unreadable watched file, unnamed tailnet node, failing `tailscale` command) do not silence other sources: the run mails new events, writes updated state/cursor, and still exits `1`.
  Output, journal, state, repository, and tests never contain a token, password, `/etc/shadow` raw digest, or mail address.

## Interface

CLI: `scripts/ap-login-alarm [--config <path>] [--state-dir <path>] [--mcp-url <url>] [--files-root <dir>]`. Prints one JSON summary line of counts and error codes; exits `0` or `1`.

## Not included

- Changes to `sshd`, `login`, `pam`, or `authorized_keys`.
- Storing or calling `ont` (the unit runs without `Environment=ONT_ROLE=`).
- Sending more than one mail per run or retrying inside the same run.
