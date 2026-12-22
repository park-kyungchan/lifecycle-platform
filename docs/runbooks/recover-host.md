# Recover the host on a bare machine

Status: **not yet proven as a whole** (commands checked without a new VM; likeliest breaks: steps 7 and 9).
- **OWNER (before step 1):** new Ubuntu 24.04 VM (2+ CPU, 8 GB RAM, 100 GB disk); remove the old node in Tailscale; revoke the old host's GitHub, Google, Anthropic, and Cloudflare tokens.

## Steps 1-5: fetch and verify the newest hot backup
```bash
# 1. Packages and tools (plus gcloud, tailscale, rustup 1.100.0):
apt-get update && apt-get install -y git python3 gnupg rclone docker.io build-essential zstd
# 2. OWNER: gcloud auth login; configure rclone remote "d" (type drive, scope drive.readonly).
# 3. Clone this public repository:
P=/root/workspace/platforms/lifecycle-platform
git clone https://github.com/park-kyungchan/lifecycle-platform "$P" && cd "$P"
# 4-5. Fetch, decrypt, verify 12-hex SHA-256 prefix, and extract corpus.dump:
W=$(umask 077 && mktemp -d /dev/shm/r.XXXXXX)
( set -euo pipefail
  mkdir -m 700 "$W/g"; export GNUPGHOME="$W/g"; trap 'gpgconf --kill gpg-agent 2>/dev/null || true' EXIT
  B=d:00-system/vps-store-backup-enc
  F=$(rclone lsf "$B" --include 'pg-hot-*.dump.gpg' | grep -E '^pg-hot-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.dump\.gpg$' | LC_ALL=C sort | tail -n 1)
  test -n "$F"; rclone copyto "$B/$F" "$W/f.gpg"
  gcloud secrets versions access latest --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46 | gpg --batch --no-tty --import
  gpg --batch --no-tty -o "$W/f.tar" -d "$W/f.gpg"
  H=$(sha256sum "$W/f.tar" | cut -c1-12); [[ "$F" == *"-$H.dump.gpg" ]]   # stops subshell on mismatch
  tar -xf "$W/f.tar" -C "$W" corpus.dump
)
```

## Steps 6-8: bare host only (never run on a host that has a store)
```bash
( set -euo pipefail
  # Guard: abort the block if PostgreSQL data or backend.json exists, or corpus.dump is missing.
  test ! -e /var/lib/agent-platform/pg/data; test ! -e /var/lib/ontology-platform/ont/v2/backend.json; test -s "$W/corpus.dump"
  # 6. Install host config, pull pinned image, and start empty ap-pg (roles + empty corpus):
  install -d -m 755 /etc/agent-platform /var/lib/agent-platform
  install -m 644 host/etc/agent-platform/policy.json deploy/deliver.json /etc/agent-platform/
  install -m 644 deploy/ap-pg.service /etc/systemd/system/; systemctl daemon-reload
  docker pull pgvector/pgvector@sha256:5b07d56d9dff59b4dcfa6bb385f1870c9c4a2f30389bab4444e8d361e0739061; systemctl start ap-pg
  # 7. Restore into empty corpus only (never --clean); create kcpalantir_ro first for ACL grants:
  test "$(docker exec --user postgres ap-pg psql -U postgres -d corpus -At -c "SELECT count(*) FROM pg_namespace WHERE nspname='work'")" = 0
  docker exec --user postgres ap-pg psql -U postgres -d postgres -v ON_ERROR_STOP=1 -c "CREATE ROLE kcpalantir_ro LOGIN NOSUPERUSER NOCREATEDB NOCREATEROLE NOREPLICATION;"
  docker exec -i --user postgres ap-pg pg_restore -U postgres -d corpus --exit-on-error < "$W/corpus.dump"
  # 8. Install roles.json and write the PostgreSQL backend marker:
  S=/var/lib/ontology-platform/ont; test ! -e "$S/v2/backend.json"; install -d -m 700 "$S" "$S/v2"
  install -m 644 deploy/roles.json "$S/roles.json"; install -m 644 deploy/roles.json "$S/v2/roles.json"
  printf '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"}]}\n' > "$S/v2/backend.json"; chmod 600 "$S/v2/backend.json"
)
```

## Steps 9-14: build, read back, and reconnect services
```bash
# 9. Build and install ont, then ap (with cargo from rustup 1.100.0 on PATH):
C=$(git rev-parse origin/main); bash engine/scripts/install-ont.sh install "$C"
CARGO_TARGET_DIR=/var/tmp/ap bash scripts/install-ap.sh install "$C"
# 10. Confirm the Brain reads, then remove ephemeral key material:
printf '{}' | ont describe && ap status --brief
GNUPGHOME="$W/g" gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf -- "$W"
```
- **11 (OWNER):** `tailscale up`; on the Windows PC run `tailscale lock sign <node-key>`; assign the previous address in the admin console or update `deploy/ont-serve.service`.
- **12 (OWNER):** sign in to `gh`, `claude`, and `agy`; configure rclone remote `gdrive-lifecycle` rooted at `00-system`.
- **13:** install `/etc/agent-platform/backup-recipient.asc` (armored public key of `vps-store-backup-key-2026-12`; `deploy/README.md`, "The store's backup"), write `/etc/agent-platform/backup.json` (`{"keep":24,"keep_daily":30,"remote":"gdrive-lifecycle:vps-store-backup-enc","recipient":"/etc/agent-platform/backup-recipient.asc"}`), run `install -d -m 755 /usr/local/lib/agent-platform && install -m 755 scripts/backup-store.sh /usr/local/lib/agent-platform/ && install -m 644 deploy/ont-backup.service /etc/systemd/system/ && systemctl daemon-reload && systemctl start ont-backup.service`, and verify the new `pg-hot-*` file on Drive.
- **14:** only after step 13, run `deploy/README.md` "Enable"; then restore the Academy store, `public` corpus vectors, firewall, LINE gateway, and phone access.

| Step | Time |
| --- | --- |
| 1-3 | 20-25 min, half owner (projected) |
| 4-7 | 163 s drill (measured); plus 686 MB image pull, 5-8 min (projected) |
| 9 | `ap` median 242 s (max 463 s), `ont` max 638 s (measured); cold 10-20 min (projected) |
| To step 10 | **40-60 min** (projected) |
| 11-14 | 2-4 h, mostly sign-ins (projected) |
