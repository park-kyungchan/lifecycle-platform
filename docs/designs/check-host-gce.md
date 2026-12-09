# Design: On-Demand GCE Spot Fallback Check Host

Status: Draft design (no VM created in this run)
Intent: `meta-opt-loop`
Scope: Second remote check spoke for `ap check` when the local PC (`ap-checks`) is unreachable and the VPS host is busy with heavy work.

---

## 1. Problem and measured motivation

The control-plane VPS (`2 vCPU`) shares `/var/lib/agent-platform/build.lock` across `ap deliver` and every local `./check` fallback. Over `/var/lib/agent-platform/checks.jsonl`:

- Whole `./check` on the 22-CPU local PC (`apcheck@ap-checks`, `n = 687`): **p50 5.0 min**, **p90 10.1 min**.
- Whole `./check` on the 2-vCPU VPS (`n = 65`): **p50 17.7 min**, **p90 44.2 min** (3.5×–4.4× slower, plus serial build-lock contention).

Over the 48-hour window `2026-12-07T02:50Z..2026-12-09T02:50Z`, `ap-deliver.service` recorded `pc_unreachable` **76 times** (when the user's PC was asleep or offline), and local fallback / direct `./check` contention caused **3 stage timeouts totaling 300.0 min wall time and 25.0M tokens**.

When the local PC is offline and heavy Rust/TypeScript checks arrive, a secondary on-demand **16-vCPU GCE Spot VM** in Google Cloud project `project-7a7ef156-6ea9-43dd-a46` (billing enabled, `compute.googleapis.com` enabled, funded by monthly Google Developer Program credits) eliminates VPS build-lock starvation with zero idle compute cost.

---

## 2. Mapping to Palantir Apollo architecture and connectivity modes

Every host in the check/delivery fleet maps directly to Palantir Apollo's Hub-and-Spoke model (`palantir/docs/apollo/core/overview.md:21-25`, `:38-40`; `palantir/docs/apollo/core/how-apollo-works.md:22-28`):

| Host / spoke | Role | Apollo connectivity mode | Corpus basis | Behavior |
| --- | --- | --- | --- | --- |
| VPS (`local`) | Hub + primary control plane + local fallback | **Connected agents** | `palantir/docs/apollo/managing-environments/environment-connection-settings.md:24-35` | Always on; continuous reporting; gaps treated as outage; runs `ap deliver`, `ap watch`, `ap check` placement, and store (`ont-sql`). |
| Local PC (`pc`, `apcheck@ap-checks`) | Primary fast check spoke (22 CPUs, $0 marginal cost) | **Intermittent agents** | `palantir/docs/apollo/managing-environments/environment-connection-settings.md:37-48` | Connects directly over Tailscale when awake; offline gaps are expected and not treated as an outage (`ap watch` preserves last-observed state across offline gaps); receives Hub-pushed `ont` syncs and `ap check` payloads. |
| GCE Spot VM (`gce`, `apcheck@ap-checks-gce`) | Secondary on-demand check spoke (16 vCPUs, credit-bounded) | **Intermittent agents** (started on demand, stopped after idle window) | `palantir/docs/apollo/managing-environments/environment-connection-settings.md:37-48` | Stopped by default (expected offline); started by Hub only when `pc` is unreachable/unavailable and host load/queue warrants heavy offload; joins Tailscale, receives `ont` sync if behind, executes `pc.sh` payloads, stops on idle. |
| Retired / disabled cloud spoke (budget cap hit or manual hold) | Out of rotation | **No connection expected** | `palantir/docs/apollo/managing-environments/environment-connection-settings.md:50-60` | Explicitly excluded from placement and Plans (manual hold or monthly budget ceiling reached); Hub issues no start commands and no sync Plans. |

### Why NOT Apollo Detached Mode

Apollo's **Detached mode** (`palantir/docs/apollo/managing-environments/detached-mode.md:11-23`) pre-stages autonomous Plans for edge environments without steady Hub connectivity; while detached, the Hub cannot issue new Plans or commands (`detached-mode.md:19,54-56`). Our GCE Spot spoke does the opposite: whenever it is powered on, it maintains a direct WireGuard connection to the Hub over Tailscale, receives synchronous `ap check` work and `ont` syncs directly from the Hub, and powers off when idle. Therefore it is modeled strictly as an **Intermittent agents** spoke (`environment-connection-settings.md:37-48`), matching `crates/ap/src/deliver_apollo.rs:18-34` (`SpokeMode::Intermittent`).

### Release-gate constraints before placement

Following Apollo's Plan-and-Constraint paradigm (`palantir/docs/apollo/core/plans-and-constraints.md:18,32,51,115-119`), `ap check` and `ap deliver` evaluate explicit, transparent preconditions before dispatching work to `gce`:

1. **Manual suppression / hold respected unconditionally** (`plans-and-constraints.md:86,172`): a store hold on host `gce` or policy `hosts.gce.enabled == false` blocks VM start and placement unconditionally.
2. **Artifact availability / engine parity constraint** (`plans-and-constraints.md:183-201`): if the worktree names an `engine/` tree id (`specs/ap/check.md` R25), `gce`'s `/home/apcheck/.cargo/bin/ont` must match that id (R19). If `gce` is booted and lags, `ap deliver` (or the pre-check sync hook using the exact R63/R69 reviewed-attempt gate) pushes `/usr/local/bin/ont` over `tailscale ssh` before placement proceeds.
3. **Failure auto-suppression** (`plans-and-constraints.md:81-86,173`): repeated start/preemption/readback failures place a short cooldown suppression on `gce` so calls fall back cleanly to `local` instead of burning VM boot cycles.
4. **Transparent blocking reason** (`plans-and-constraints.md:51,119`): every fallback records an explicit reason in `checks.jsonl` (`gce_budget_cap`, `gce_start_failed`, `gce_preempted`, `gce_engine_differs`, `gce_busy`) — never silent drops.

---

## 3. Placement policy and start/stop lifecycle (zero idle cost)

### 3.1 Policy configuration (`host/etc/agent-platform/policy.json`)

Extend `hosts` (currently `hosts.pc` only per `specs/ap/check.md` R16) with an optional `hosts.gce` object:

```json
"hosts": {
  "pc": {
    "ssh": "apcheck@ap-checks",
    "work": "/home/apcheck/work/ap-checks",
    "busy_load": 1.0,
    "min_available_mb": 2048
  },
  "gce": {
    "ssh": "apcheck@ap-checks-gce",
    "work": "/home/apcheck/work/ap-checks",
    "busy_load": 1.0,
    "min_available_mb": 4096,
    "project": "project-7a7ef156-6ea9-43dd-a46",
    "zone": "asia-northeast3-a",
    "instance": "ap-checks-gce",
    "idle_stop_seconds": 600,
    "monthly_budget_usd": 25.0,
    "hourly_rate_usd": 0.38,
    "heavy_commands": ["./check", "./check test", "./check lint", "./check engine", "cargo"]
  }
}
```

### 3.2 Trigger conditions (when to wake GCE)

`ap check` evaluates placement in strict cost order:

1. **Try `pc` first** (`specs/ap/check.md` R4, R19): if `hosts.pc` responds, matches `engine/`, and has load/memory headroom -> run on `pc` ($0 cost).
2. **Gate GCE wake-up**: do NOT wake `gce` for lightweight checks (`./check content`, `./check python`, short `bun test`) or when the VPS is idle and the build lock is free. Wake `gce` ONLY when ALL of the following hold:
   - `pc` did not take the call (`pc_unreachable`, `pc_busy`, `pc_memory_low`, or `pc_lost`; NOT `pc_engine_differs` when `pc` is up — fix `pc` sync instead).
   - The command is heavy (matches `heavy_commands`, e.g., whole `./check`, `./check test`, `./check lint`, `./check engine`, or `cargo ...`).
   - Either `/var/lib/agent-platform/build.lock` is currently held (`flock -n` would block) OR VPS 1-min load >= 1.5 OR a concurrent heavy check queue exists (`--prefer-remote` / door queue depth >= 1).
   - No active manual hold on `gce`, and tracked monthly spend (`gce-usage.jsonl`) < `monthly_budget_usd`.
3. **Start-on-demand**:
   - Check instance status via `gcloud compute instances describe ap-checks-gce --project ... --zone ... --format='value(status)'`.
   - If `TERMINATED` (stopped), run `gcloud compute instances start ...` (serialized under a local lock `/run/lock/ap-gce-lifecycle.lock` so concurrent checks trigger only one start).
   - Wait up to 90 s for `tailscale ping --c 1 --timeout 10s ap-checks-gce` + `PROBE` over `tailscale ssh apcheck@ap-checks-gce`.
   - If start fails or Spot capacity is unavailable (`ZONE_RESOURCE_POOL_EXHAUSTED`), record reason `gce_start_failed` and fall back to `local` immediately.
4. **Stop-on-idle (two independent layers, belt-and-suspenders)**:
   - **VM-side self-shutdown timer** (`ap-gce-idle-stop.timer` on the VM, every 2 min): checks whether any `flock` is held under `/home/apcheck/work/ap-checks/locks/*` or any `bwrap`/`cargo` child of `apcheck` is active, and checks newest mtime of `/home/apcheck/work/ap-checks/used/*` (plus VM uptime >= `idle_stop_seconds`, default 600 s). If idle > 10 min, runs `sudo /sbin/poweroff` (which transitions the GCE VM to `TERMINATED`, stopping vCPU/RAM billing while preserving the persistent SSD with warm `cargo-home`, `targets/`, and `bun-cache`).
   - **VPS-side watchdog** (`ap watch` or a small systemd timer): if `gce` has been `RUNNING` with zero active `checks.jsonl`/`door.jsonl` calls for > 20 min, calls `gcloud compute instances stop ap-checks-gce --quiet` so a wedged VM can never burn credits overnight.
   - **Hard maximum wall-clock safety cap**: GCE instance `--max-run-duration=3h` + `--instance-termination-action=STOP` guarantees a single boot can never exceed 3 hours (~$1.14 max blast radius) even if both idle stoppers fail.

### 3.3 Handling Spot preemption

Compute Engine Spot VMs can be preempted with 30 seconds notice (`ultra-research.md:19`).
- Under `crates/ap/src/check/pc.sh` (`specs/ap/check.md` R11), if `gce` is preempted mid-check, the `tailscale ssh` stream ends without the trailing `\0ap-check <nonce> <status> <lowest MB>` status line.
- `ap check` ALREADY handles this via the `pc_lost` recovery path (extended to `gce_lost`): prints `check: on this host (gce_lost)` and runs the command once on `local` within the remaining timeout — zero silent false passes, zero lost work!
- Because `cargo-home`, `bun-cache`, and `targets/<key>` live on the stopped VM's persistent balanced/SSD disk (not destroyed on `STOP`), the next start resumes with warm incremental caches.

---

## 4. Machine spec, disk, and monthly cost bound

### 4.1 Machine and region choice

From `ws-meta-opt-loop/ultra-research.md:20-22` (Spot pricing varies up to once/day; verify live billing SKU before provisioning):

| Option | vCPU / RAM | Est. Spot rate (`us-central1`) | Est. Spot rate (`asia-northeast3`) | Notes |
| --- | --- | --- | --- | --- |
| `e2-highcpu-16` | 16 vCPU, 16 GB | ~$0.24/hr | ~$0.28/hr | Matches PC's 15.5 GB RAM; tight if parallel Rust links run. |
| **`e2-standard-16` (recommended)** | **16 vCPU, 64 GB** | **~$0.32/hr** | **~$0.38/hr** | Eliminates OOM/linker pressure during full `./check` + `engine/` builds; allows 2 concurrent worktree checks cleanly. |

- **Recommended region**: `asia-northeast3` (Seoul, low Tailscale DERP/direct latency to Korea/PC and acceptable to VPS) or `us-central1` (~16% cheaper compute, slightly higher git-bundle RTT). Because bundles are incremental (`specs/ap/check.md` Interface: diff bundle against `repos/<key>/HEAD`), compute speed dominates; `us-central1` saves ~16% per hour while `asia-northeast3` reduces SSH RTT. Either fits comfortably inside the budget below.
- **Persistent disk**: `50 GiB pd-balanced` (Ubuntu 24.04 LTS + Rust toolchain + `cargo-home` + `targets/` + `bun-cache`), ~$0.10/GiB-month = **~$5.00/month** fixed storage cost while `TERMINATED` (or `40 GiB` = ~$4.00/month). No static external IP (ephemeral external IP only while `RUNNING` for `cargo fetch` / `bun` / Tailscale DERP -> $0 while stopped).

### 4.2 Monthly cost bound against Google Developer Program credits

Google AI Ultra includes monthly Google Developer Program credits (**$40/month** on Ultra 5x, **$100/month** on Ultra 20x; `ultra-research.md:5-7`):

- Fixed disk cost (`50 GiB pd-balanced`): **~$5.00/mo**.
- Variable Spot compute (`e2-standard-16` @ $0.38/hr worst-case `asia-northeast3`, billed per second after 1-min minimum):
  - At **50 heavy fallback hours/month** (~300–400 full `./check` runs, well above current 48h load): `50 × $0.38 = $19.00/mo`.
  - Total at 50 hr/mo: **~$24.00/mo** — comfortably under the $40/mo Ultra 5x credit tier (and <25% of Ultra 20x).
- **Hard software budget cap** (`monthly_budget_usd: 25.0` in `policy.json`):
  - Every `gce` start/stop interval is logged to `/var/lib/agent-platform/gce-usage.jsonl` (`start`, `stop`, `seconds`, `est_usd`).
  - Once calendar-month `est_usd + fixed_disk_usd >= monthly_budget_usd`, `ap check` refuses to wake `gce` (`reason: gce_budget_cap`), falls back to `local`, and emits an `info` finding so credits are never exceeded into out-of-pocket charges.
  - Pair with a **Google Cloud Billing Budget alert** at 50% ($15), 80% ($24), and 100% ($30) in the Cloud Console (user step).

---

## 5. Tailscale join, tags, and ACL/Grant policy

Tailscale SSH authenticates and encrypts connections over WireGuard using node keys with centralized policy-controlled authorization and near-instant revocation (`docs/tailscale/01-tailscale-com-tailscale-ssh.md:70-76,88`). No static SSH private keys are stored on the VPS or the VM.

### 5.1 Identity and tag model

- Create a dedicated reusable (or single-use during VM image bootstrap) **tagged Tailscale auth key** bound to `tag:ap-check-gce` (non-ephemeral so the persistent VM keeps its node identity `ap-checks-gce` across stop/start cycles; disable key expiry only if desired, or refresh on rebuild).
- On the VM, run Tailscale SSH server (`docs/tailscale/01-tailscale-com-tailscale-ssh.md:105-120`):
  ```sh
  sudo tailscale up --auth-key="<one-time-tagged-key>" --hostname=ap-checks-gce --advertise-tags=tag:ap-check-gce --ssh
  ```
- Create the unprivileged checks user `apcheck` (no password, no sudo except the single idle-stop systemd unit, no GCP metadata access needed inside `bwrap` because `pc.sh` isolates the command in an empty network namespace with loopback only per `specs/ap/check.md` R8!).
  - **CRITICAL GCE security requirement**: `pc.sh` runs the check command inside `bwrap --unshare-net` (no network interface except loopback, `specs/ap/check.md` R8), which already blocks `169.254.169.254` (GCE metadata server) during check execution. **Additionally**, attach a **zero-scope / no-service-account** (`--no-service-account --no-scopes`) configuration to the GCE VM so even the `cargo fetch` / `bun` pre-fetch sandbox (R18, which has host network access) CANNOT mint any GCP IAM token from `169.254.169.254`!

### 5.2 Tailnet policy rules (Grants + SSH, applied by the user)

Tailscale recommends **Grants** over legacy ACLs for new rules (`docs/tailscale/03-tailscale-com-grants-vs-acls.md:14,45-49,59-67`), alongside a Tailscale SSH rule permitting port 22 and user `apcheck` (`docs/tailscale/01-tailscale-com-tailscale-ssh.md:108-113`):

```hujson
{
  "tagOwners": {
    "tag:ap-check-gce": ["autogroup:admin"]
  },
  "grants": [
    {
      "src": ["tag:vps"],
      "dst": ["tag:ap-check-gce"],
      "ip": ["tcp:22"]
    }
  ],
  "ssh": [
    {
      "action": "accept",
      "src": ["tag:vps"],
      "dst": ["tag:ap-check-gce"],
      "users": ["apcheck"]
    }
  ]
}
```

Security properties:
- **One-way**: `tag:vps` -> `tag:ap-check-gce` on `tcp:22` as user `apcheck` ONLY (never `root`, never `tag:ap-check-gce` -> `tag:vps`, never `tag:ap-check-gce` -> `tag:pc`).
- **Least privilege**: `ap` already enforces `valid_pc_ssh` (`apcheck@<node>`, `specs/ap/deliver.md` R60), rejecting `root@*` in client code as well as tailnet policy.
- **Instant kill switch**: removing the `ssh` / `grants` entry revokes all active and future connections within seconds (`docs/tailscale/01-tailscale-com-tailscale-ssh.md:88`).

---

## 6. Reusing the exact `pc.sh` contract and engine sync

### 6.1 `pc.sh` contract (`crates/ap/src/check/pc.sh`)

Zero changes are required to `crates/ap/src/check/pc.sh` itself! The GCE VM provides the exact Linux userland `pc.sh` expects (`specs/ap/check.md` R6–R12, R18):
- OS: Ubuntu 24.04 LTS (`bwrap`, `git`, `flock`, `sha256sum`, `tar`, `python3`, `gcc`/`pkg-config`/build-essential, `sqlite3`).
- Account `apcheck` with `$HOME/.profile` putting Rust (`rustup` matching repo `rust-toolchain.toml`), `bun`, and `/home/apcheck/.cargo/bin` on `PATH`.
- Directory `/home/apcheck/work/ap-checks` owned by `apcheck` (mode `0700`): `pc.sh` automatically creates and maintains `trees/`, `repos/`, `targets/`, `cargo-home`, `bun-cache`, `locks/`, `used/`, and `tmp/`, and runs 7-day GC (R12).
- `PROBE` (`crates/ap/src/check.rs` R4): reads `nproc`, `/proc/loadavg`, `/proc/meminfo` (`MemAvailable`), `ont --version`, and `repos/<key>/HEAD`. Because there is no `/mnt/c/.../powershell.exe` on native Linux, R4's step (b) gracefully falls back to `(a)` (`MemAvailable`) alone — already specified and tested in `specs/ap/check.md` R4!
- Environment: `pc.sh` sets `AP_CHECK_HOST=pc` (or `AP_CHECK_HOST=remote` in a future cleanup; keeping `AP_CHECK_HOST=pc` preserves 100% compatibility with existing `ci/skips.json` and `./check` skip sites!).

### 6.2 `ont` engine sync (`specs/ap/deliver.md` R60–R63, R69)

Because `gce` is an **Intermittent agents** spoke that is stopped most of the time:
- **`ap deliver` does NOT wake `gce` just to push `ont`** (avoiding unnecessary VM boots on every merge).
- Instead, extend `deliver.json` (or reuse `deliver::pc_push` from the `ap check` wake-up helper) so that:
  1. When `ap deliver` runs while `gce` happens to be `RUNNING`, it pushes `/usr/local/bin/ont` to `apcheck@ap-checks-gce:/home/apcheck/.cargo/bin/ont` using the exact R61/R63/R69 reviewed-attempt gate (`host: gce`), recording an `install` object on host `gce`.
  2. When `ap check` wakes `gce` and the first `PROBE` returns `engine != HEAD:engine` (while the VPS holds a closed `installed` local attempt with `head` + `review` for that `HEAD:engine`), `ap check` (via `ap deliver` or a shared push helper) triggers one reviewed `ont` push to `apcheck@ap-checks-gce` (takes ~2–4 s for a ~15 MB binary over Tailscale) and re-probes once before dispatching `pc.sh`.
  3. If the VPS local `ont` lacks an accepted local install record (`no_local_installed_attempt` / `local_attempt_missing_review`), the push fails transparently with the exact constraint code (Task 1) and opens a `watch:delivery` finding rather than silently spinning.

---

## 7. What the user must do (exact prerequisites before implementation)

No VM, Tailscale key, or ACL edit is made by this design. To enable implementation and provisioning:

1. **Confirm credit tier and budget cap**: confirm whether Google account `c` is on Ultra 5x ($40/mo credits) or Ultra 20x ($100/mo credits), and approve the software monthly cap (proposed: **$25/mo** including ~$5/mo for 50 GiB `pd-balanced` disk) and region (`asia-northeast3-a` vs `us-central1-a`).
2. **Set a Cloud Billing Budget alert**: in Google Cloud Console -> Billing -> Budgets & alerts for `project-7a7ef156-6ea9-43dd-a46`, add an alert at $15 / $24 / $30 per month (email notification).
3. **Apply the Tailscale tailnet policy**: add `tag:ap-check-gce`, the `grants` rule (`tag:vps` -> `tag:ap-check-gce`, `tcp:22`), and the `ssh` rule (`users: ["apcheck"]`) from Section 5.2 in the Tailscale Admin Console.
4. **Generate one tagged Tailscale auth key**: create a single-use, non-ephemeral auth key tagged `tag:ap-check-gce` in Tailscale Admin Console and supply it interactively during one-time VM bootstrap (never committed to Git or stored in transcripts).
5. **Approve the implementation units** (separate future PRs):
   - Unit A (`contract`, `lifecycle-platform`): extend `specs/ap/check.md` + `crates/ap/src/check.rs` + `policy_check.rs` for optional `hosts.gce` fallback, `gcloud` start/stop lifecycle, `gce-usage.jsonl` budget cap, and on-wake `ont` sync.
   - Unit B (`effect`, host provisioning): one-time idempotent bootstrap script `scripts/provision-gce-check-host.sh` (creates Spot `e2-standard-16` with `--no-service-account --no-scopes --max-run-duration=3h --instance-termination-action=STOP`, installs `bwrap`/Rust/`bun`/`apcheck`/`ap-gce-idle-stop.timer`, joins Tailscale).

---

## 8. Undo / rollback

- **Instant disable**: set a store hold on host `gce` (or remove `hosts.gce` from `host/etc/agent-platform/policy.json`) — `ap check` immediately reverts to `pc` -> `local` only.
- **Zero-cost teardown**: `gcloud compute instances delete ap-checks-gce --project project-7a7ef156-6ea9-43dd-a46 --zone <zone>` (deletes VM and boot disk, bringing ongoing cost to $0.00/mo) and remove `tag:ap-check-gce` from the Tailscale tailnet policy.
