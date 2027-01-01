# Recover the host on a bare machine

Status: **followed by a stranger on 2027-01-01 on an empty machine with invented stores: steps 1, 3 to 10 and 13 as written in 10 minutes; the delivery of step 14 was refused; 2, 11, 12 and the real sizes still not shown; steps 1, 7, 9, 10 and 13 changed since**.
- **OWNER (before step 1):** new Ubuntu 24.04 VM (2+ CPU, 8 GB RAM, 100 GB disk; in this Google project a VM gets no outside address: create it with `--no-address` and reach it by `gcloud compute ssh --tunnel-through-iap` with OS Login); remove the old node in Tailscale; revoke the old host's GitHub, Google, Anthropic, and Cloudflare tokens. **Prove that the old host is off** (its panel says stopped) before step 11: two hosts that both write make two "newest" backups. If the provider has an image of the old host, **nobody starts it**: it would wake every timer, and its old data would become the newest backup and the newest copies. No way to use one is written yet.

## Steps 1-5: fetch and verify the newest hot backup
```bash
# 1. Packages and tools (plus gcloud, tailscale):
apt-get update && apt-get install -y curl git python3 python3-venv gnupg rclone docker.io build-essential zstd
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --default-toolchain 1.100.0
ln -s /root/.cargo/bin/{cargo,rustc,rustup} /usr/local/bin/ && env -i HOME=/root PATH=/usr/local/bin:/usr/bin:/bin cargo --version   # services find no other cargo (not tried yet)
# 2. OWNER: one Google sign-in is enough because the key and backup are in the same account (gcloud auth login --enable-gdrive-access gives both); configure rclone remote "d" (type drive, scope drive.readonly).
# 3. Clone this public repository:
P=/root/workspace/platforms/lifecycle-platform; git clone https://github.com/park-kyungchan/lifecycle-platform "$P" && cd "$P"
# 4-5. Fetch, decrypt, and verify 12-hex SHA-256 prefix (keeps $W/f.tar only on match):
W=$(umask 077 && mktemp -d /dev/shm/r.XXXXXX)
( set -euo pipefail
  mkdir -m 700 "$W/g"; export GNUPGHOME="$W/g"; trap 'gpgconf --kill gpg-agent 2>/dev/null || true' EXIT
  B=d:00-system/vps-store-backup-enc
  F=$(rclone lsf "$B" --include 'pg-hot-*.dump.gpg' | grep -E '^pg-hot-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.dump\.gpg$' | LC_ALL=C sort | tail -n 1)
  test -n "$F"; rclone copyto "$B/$F" "$W/f.gpg"
  gcloud secrets versions access latest --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46 | gpg --batch --no-tty --import
  gpg --batch --no-tty -o "$W/f.tar.part" -d "$W/f.gpg"
  H=$(sha256sum "$W/f.tar.part" | cut -c1-12); [[ "$F" == *"-$H.dump.gpg" ]] || { rm -f -- "$W/f.tar.part"; false; }; mv -- "$W/f.tar.part" "$W/f.tar"; echo "$F"
)
```

## Steps 6-8: bare host only (never run on a host that has a store)
```bash
( set -euo pipefail
  test ! -e /var/lib/agent-platform/pg/data; test ! -L /var/lib/agent-platform/pg/data; test ! -e /var/lib/ontology-platform/ont/v2/backend.json; test ! -L /var/lib/ontology-platform/ont/v2/backend.json; test -s "$W/f.tar"   # bare-host guard
  # 6. Install host config, pull pinned image, and start empty ap-pg (roles creates ont_engine, kcpalantir_ro, empty corpus):
  install -d -m 755 /etc/agent-platform /var/lib/agent-platform; install -m 644 host/etc/agent-platform/policy.json deploy/deliver.json /etc/agent-platform/
  install -m 644 deploy/ap-pg.service /etc/systemd/system/; systemctl daemon-reload
  docker pull pgvector/pgvector@sha256:5b07d56d9dff59b4dcfa6bb385f1870c9c4a2f30389bab4444e8d361e0739061; systemctl start ap-pg; systemctl enable ap-pg   # enable: a delivery enables only units that are new to the host
  # 7. Restore into empty corpus via ap-pg restore (refuses non-empty target, --exit-on-error --single-transaction, never --clean), then count work against corpus.counts.json:
  python3 -I -B scripts/ap-pg restore --file "$W/f.tar" --database corpus --into corpus; python3 -I -B scripts/recover-counts "$W/f.tar" corpus   # must print equal before step 13 (else the next backup makes a bad restore newest)
  # 8. Install roles.json and write the PostgreSQL backend marker:
  S=/var/lib/ontology-platform/ont; test ! -e "$S/v2/backend.json"; install -d -m 700 "$S" "$S/v2"
  install -m 644 deploy/roles.json "$S/roles.json"; install -m 644 deploy/roles.json "$S/v2/roles.json"
  printf '{"backend":"postgresql","socket_dir":"/run/ap-pg/socket","port":5432,"database":"corpus","user":"ont_engine","domains":[{"name":"work","pg_schema":"work"}]}\n' > "$S/v2/backend.json"; chmod 600 "$S/v2/backend.json"
)
```
Reset after a partial failure in steps 6-8 (known-new machine only): `test ! -e /usr/local/bin/ont && python3 -I -B scripts/ap-pg undo --remove-data --confirm && rm -f /var/lib/ontology-platform/ont/v2/backend.json`.
When step 7 says `DIFFERS`, or the dump holds no `corpus.counts.json`: stop and give the Lead the counts; the Lead chooses the dump, and the reset line comes before another try.

## Steps 9-14: build, read back, and reconnect services
```bash
( set -euo pipefail; test -s /var/lib/ontology-platform/ont/v2/backend.json   # only after step 8
# 9. Build and install ont, then ap:
export PATH="$HOME/.cargo/bin:$PATH"; C=$(git rev-parse origin/main); bash engine/scripts/install-ont.sh install "$C"
CARGO_TARGET_DIR=/var/tmp/ap bash scripts/install-ap.sh install "$C" && bash scripts/install-content.sh install "$C"   # without content/ every `ap deliver` ends pair_differs
# 10. Confirm the Brain reads, export public recipient key for step 13, then remove ephemeral key material:
printf '{}' | ont describe && ap status --brief
GNUPGHOME="$W/g" gpg --batch --no-tty --armor --export > /etc/agent-platform/backup-recipient.asc && chmod 644 /etc/agent-platform/backup-recipient.asc
GNUPGHOME="$W/g" gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf -- "$W"; ls /dev/shm   # no r.* and no lc-key.* left
)
```
- **11 (OWNER):** `tailscale up` under the old node's name (the LINE webhook and every page address hang on it); on the Windows PC run `tailscale lock sign <node-key>`; assign the previous address in the admin console (the host firewall, the SSH listener and `host/deployments/` name it). `deploy/ont-serve.service` stays disabled. Read back: `tailscale status --self`, `tailscale lock status`.
- **12 (OWNER):** sign in to `gcloud` (also `gcloud auth application-default login`), `gh`, `claude` and each `agy` account of `accounts` in the policy; configure the rclone remote `gdrive-lifecycle` (type drive, scope `drive.file`, `root_folder_id` from `host-state/rclone.txt`, which the command under step 14 unpacks through the remote `d`: run it before this step) **with the OAuth client of the old host**: that scope shows a client only its own files. Read back: `rclone lsf gdrive-lifecycle:vps-store-backup-enc --include 'pg-hot-*.dump.gpg' | LC_ALL=C sort | tail -n 1` names the file of step 4; an error or an empty answer means the wrong client or folder, and step 13 must not run.
- **13:** only after step 7's count said `equal` (otherwise the next backup makes a bad restore the newest copy), verify `/etc/agent-platform/backup-recipient.asc` (exported in step 10; `deploy/README.md`, "The store's backup"), write `/etc/agent-platform/backup.json` (`{"remote":"gdrive-lifecycle:vps-store-backup-enc","recipient":"/etc/agent-platform/backup-recipient.asc"}`), run `install -d -m 755 /usr/local/lib/agent-platform && install -m 755 scripts/backup-store.sh /usr/local/lib/agent-platform/ && install -m 644 deploy/ont-backup.service /etc/systemd/system/ && systemctl daemon-reload && systemctl start ont-backup.service`, and verify the new `pg-hot-*` file on Drive.
- **14:** only after step 13, follow `docs/runbooks/recover-services.md`: the Academy store, the private copies, the host settings, the sign-ins of the services, then the timers group by group. Do not run `deploy/README.md` "Enable" on its own here: on a pair already at the tip a delivery installs no unit (`specs/ap/deliver.md` R48); the first delivery by hand also builds `ont-pg-corpus` and may activate the store's layout (`"end":"ddl_activated"`), so run it until `"end":"current"` and `"ont_pg_corpus"` has `"result":"installed"` or `"same"` (anything else goes to the Lead).
  - Non-secret host settings (firewall rules, drop-ins, `/etc/gitconfig`, `backup*.json`, `rclone.txt` summary) can be taken from `host-state/` in the newest live copy (`vps-live-copy-enc`); follow its `RESTORE.txt` and `ABSENT.txt`. It needs steps 1-2 alone, so it runs before step 12. Keep only the key in `/dev/shm` and stage the archive in `/var/tmp` (about 650 MB unpacked): `( set -euo pipefail; umask 077; K=$(mktemp -d /dev/shm/lc-key.XXXXXX); S=$(mktemp -d /var/tmp/lc-restore.XXXXXX); mkdir -m 700 "$K/g"; export GNUPGHOME="$K/g"; trap 'gpgconf --kill gpg-agent 2>/dev/null || true; rm -rf -- "$K"' EXIT; L=d:00-system/vps-live-copy-enc; F=$(rclone lsf "$L" --include 'live-copy-*.tar.gz.gpg' | grep -E '^live-copy-[0-9]{8}T[0-9]{6}Z-[0-9a-f]{12}\.tar\.gz\.gpg$' | LC_ALL=C sort | tail -n 1); test -n "$F"; rclone copyto "$L/$F" "$S/live-copy.tar.gz.gpg"; gcloud secrets versions access latest --secret vps-store-backup-key-2026-12 --project project-7a7ef156-6ea9-43dd-a46 | gpg --batch --no-tty --ignore-time-conflict --ignore-valid-from --import; gpg --batch --no-tty --quiet --ignore-time-conflict --ignore-valid-from -o "$S/live-copy.tar.gz.part" -d "$S/live-copy.tar.gz.gpg"; H=$(sha256sum "$S/live-copy.tar.gz.part" | cut -c1-12); [[ "$F" == *"-$H.tar.gz.gpg" ]] || { rm -f -- "$S/live-copy.tar.gz.part"; false; }; mv -- "$S/live-copy.tar.gz.part" "$S/live-copy.tar.gz"; mkdir -m 700 "$S/extract"; tar -xzf "$S/live-copy.tar.gz" -C "$S/extract" RESTORE.txt host-state; echo "unpacked in $S/extract; remove $S when done" )`.
- **What no copy holds:** sign-ins/tokens/OAuth (`gh`, `claude`, `agy`, Google, Anthropic, Cloudflare, Tailscale key/lock, `rclone.conf`; each remote's type and `root_folder_id` stand in `host-state/rclone.txt`); `/var/lib/agent-platform/pg/secrets.json` (regenerated by `ap-pg prepare`); the LINE gateway's unit and settings, the phone's state and pairing, `/etc/gang-a`, `/etc/phone-agent`, `/var/lib/ontology-platform/academy/roles.json`, `/root/.claude/settings.json` (beyond its hooks), the drop-ins of `sshd` and `tailscaled`, and the two `/etc/agent-platform/edu-ops-*.env` files (`host-state/ABSENT.txt` names them and every other file nobody listed).
- **Also omitted:** `public` vectors (`public.corpus_chunks`, not in `ap-pg-hot-*`; use daily `ap-pg-*.dump` or `lifecycle-corpus`); in `ap-live-copy`: uncommitted changes/stashes/ignored files, symlinks, credential/env/archive files, pupil-term-filtered files, and excluded dirs (`edu`, `acad`, `academy`, `student`, `lesson`, `roster`, `dailytest`, `alimtalk`, `phone`, `private`, `real`, `wt`, `target`, `node_modules`, `.git`, `.ssh`, `.gnupg`, `__pycache__`, `store`, `data`, `evidence`, `batch`, `proof`, checkpoint/export/backup/dump dirs).

| Step | Time (measured on 2026-12-22 empty 2-vCPU VM, unless noted) |
| --- | --- |
| 1-3 | 1.0 min active / 2.4 min wall (`apt-get` 30 s, `rustup 1.100.0` 25 s, clone 5 s); step 2 owner sign-in excluded |
| 4-8 | 0.9 min (`rclone` 12 s, decrypt/verify/extract 2 s, pull+`ap-pg` 19 s, `pg_restore` 24 s, configs 1 s) |
| 9-10 | 5.7 min build (`ont` 2m48s, `ap` 2m51s) + 1.3 min read-back/cleanup (`describe`+`status` <1 s) |
| To step 10 | **12.0 min** wall to read-back (**13.2 min** through `ont get` and cleanup; **9.1 min** active) |
| 11-14 | 2-4 h, mostly sign-ins (projected; not yet drilled) |
