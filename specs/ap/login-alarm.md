# Login alarm: notify the owner of root logins, auth file changes, and tailnet changes

Purpose: `scripts/ap-login-alarm`, run every five minutes by `deploy/ap-login-alarm.timer`, mails the owner in Korean through the Hostinger Mail MCP server whenever a root or SSH login, failed login, authentication file change, or tailnet membership/lock-key change occurs.

## Requirements

- R1: Sources.
  Each run reads: (a) the systemd journal once (`journalctl --no-pager --all -o json --since @<since - 600> -t sshd -t sshd-session -t login`), skipping entries whose key is in `seen` (no `--cursor`, no `--after-cursor`, no `-n 1` tail);
  an entry key is its usable `__CURSOR` or else the SHA-256 of its raw line.
  Journal output is read as bytes and split only on `b"\n"` (never `splitlines()`, because U+2028 and U+2029 appear raw in JSON);
  a line that is not a JSON object counts as one `"읽을 수 없는 기록"`, marks an error, and the rest goes on.
  Only entries with `_UID` equal to `0` count as logins or failures (other accounts with those tags become one summary line, `"다른 계정 기록"`).
  An entry whose `MESSAGE` is null/non-text or whose `__REALTIME_TIMESTAMP` cannot be read becomes one summary line (`"읽을 수 없는 기록"`), marks an error, and the rest goes on;
  an accepted login with an unreadable time is still mailed under `"처음 보는 접속"` with `"시간 알 수 없음"`.
  SSH source is the last `from <ip>` followed by `port N` or end of line (or `not allowed` on `User ... not allowed`), validated as an IP address (`unknown` otherwise, never matching a forged user name).
  Console `ROOT LOGIN`, `FAILED LOGIN`, and `TOO MANY LOGIN TRIES` match case-insensitively with quotes stripped (`from` host when present, unparseable `ROOT LOGIN` as `unknown`, never known).
  SSH failures (`error: PAM: Authentication failure`, `Failed ...`, `Invalid user`, `error: maximum authentication attempts exceeded`, `User ... not allowed`) group by `_PID`: `error: PAM: Authentication failure` and `Failed` count as the higher of the two numbers, while the others count only when that `_PID` has neither.
  (b) SHA-256 digests of `/etc/passwd`, `/root/.ssh/authorized_keys`, `/etc/pam.d/login`, `/etc/pam.d/sshd`, and `/etc/sudoers`, plus an HMAC-SHA256 of `/etc/shadow` using a 32-byte random key stored in `<state-dir>/shadow.key` (mode `0600`);
  and (c) `tailscale status --json` (`BackendState` must equal `"Running"`;
  `Self` and `Peer` excluding `Tags` containing `"tag:ingress"`, reading `DNSName` or `HostName`) and `tailscale lock status --json` (`Enabled` and `TrustedKeys`, each entry carrying a non-empty string `Public`, or `null` when `Enabled` is false).
- R2: State and first run.
  State lives in `/var/lib/agent-platform/login-alarm/state.json` (mode `0600`, written atomically by rename).
  State keeps `since` (epoch seconds at the start of the last run whose mail was accepted or that had nothing to say) and `seen` (a map from entry key to the epoch seconds when it was handled, pruned after 15 minutes while still checked against the loaded map for that run).
  The first run records events from its own start on (seeding earlier entries from `since - 600` into `seen` without mailing them) and writes state only after sending `"감시를 시작했습니다"`.
  Later runs advance `since`, `seen`, and other source state only for sources that succeeded, and only after the mail is accepted or there is nothing to report.
  Persistent partial failures (unreadable watched file, unnamed tailnet node, failing `tailscale status`/`lock`) are recorded under `issues` in `state.json` so each is mailed once and cleared on recovery.
  When the oldest journal entry (`journalctl --no-pager -o json --lines=+1`) is younger than `since` (or the journal is empty), the run emits `"기록이 비었습니다"` once and handles everything read as usual.
  If the oldest entry cannot be parsed or lacks a valid timestamp, it counts as `"읽을 수 없는 기록"`, marks an error, and reading goes on.
- R3: Mail and formatting.
  At most one mail is sent per run over HTTPS JSON-RPC to `https://mcp.mail.hostinger.com/mcp` (supporting `text/event-stream` responses split only on `\r\n`, `\n`, or `\r`, keeping `Mcp-Session-Id`, and refusing HTTP redirects so the token is never forwarded, failing with `mail:HTTP_<code>`).
  The MCP URL is parsed with `urlsplit`, refusing any username or password and admitting only `https` with a hostname or `http` to loopback hostnames `127.0.0.1` and `::1` (`bad_mcp_url`).
  A watched file stands in the mail under its Korean name (`계정 목록(passwd)`), never as its path: the web firewall of the mail service refuses a body that holds `/etc/passwd` or `/etc/shadow` with HTTP 403.
  When the service refuses the `send_email` call of a later run itself with 400, 403, 406, 413 or 422 (the mail did not go), as the HTTP code or as the `status` of the tool's answer, the same run keeps the refused text in `<state-dir>/refused-<first 12 hex of the text's SHA-256>.txt` (mode `0600`;
  the same text is the same file and no other text replaces it;
  whoever shows it to the owner removes it) and sends one mail with the counts alone (unknown events, the accepted logins among them, usual devices) and the hint to ask an agent for the details, so that one refused text never holds back every later event.
  Then the state advances, the error is `mail:HTTP_<code>:counts_only` or `mail:send_email_status_<code>:counts_only`, and the run exits `1`. When the counts are refused too, the run ends as any failed mail: no state is written.
  A tool call succeeds only when `isError` is false and the parsed JSON `status` is an exact integer from `200` to `299` (missing, string, boolean, or other values fail and leave state unchanged, but for a refused text as above).
  Config (`/root/.config/hostinger-mail/config.json` by default) and `token_file` are read with `O_NOFOLLOW` and accepted only when owned by root with mode `0600` (no group/other bits).
  Accepted logins whose source is in `known_sources` appear under `"평소 기기"`; all other events appear above it under `"처음 보는 접속"`.
- R4: Failure and confidentiality.
  Any missing/unreadable/malformed/non-private config, token, state, shadow key, journal, file, tailscale output (including `BackendState` other than `"Running"` or a `TrustedKeys` entry without a non-empty string `Public`), or mail send (including HTTP redirects) exits `1` (so `ap watch` opens `failed ap-login-alarm.service`).
  Partial errors (unreadable journal entry, unreadable watched file, unnamed tailnet node, failing `tailscale` command) do not silence other sources: the run mails new events, writes updated state, and still exits `1`.
  Output, journal, state, repository, and tests never contain a token, password, `/etc/shadow` raw digest, or mail address.

## Interface

CLI: `scripts/ap-login-alarm [--config <path>] [--state-dir <path>] [--mcp-url <url>] [--files-root <dir>]`. Prints one JSON summary line of counts and error codes; exits `0` or `1`.

## Not included

- Changes to `sshd`, `login`, `pam`, or `authorized_keys`.
- Storing or calling `ont` (the unit runs without `Environment=ONT_ROLE=`).
- Sending more than one mail per run, or sending the same text again inside the same run.
