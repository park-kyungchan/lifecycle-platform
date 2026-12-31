# Google credits, batch jobs, Drive and archives

Read this when work shall run on the Google subscription or the cloud credits, or when data goes to Drive or Cloud Storage. Models and accounts are those the policy file admits.

## What to spend first

- `ap status --quota --text` shows the windows, `ont render <<< '{"view":"credit_pools"}'` the credits with their last day. The rolling windows of the subscription (Helium in bulk) come before metered credits, and among credits the one that ends first. Colab only when that view lists it.
- Do not ask `gcloud billing budgets` for a balance: it hangs on a question. In an Antigravity session put `HOME=/root` before `gcloud` and `rclone`, or they find no login.
- Creative studio tools: only when the user names the tool for the task; never for a screen, a page, a picture or a 3D asset of ours.

## Batch jobs

`ap-batch-vertex` and `ap-batch-claude` take work that is not urgent, at half price (audits, extraction, evaluations, embeddings). Run `describe` first; when the command is not on the path, it is `/var/lib/agent-platform/deliver/lifecycle-platform/scripts/<name> describe`.

- Academy work goes to batch with `--academy`, pupil data included, by the user's word of 2026-12-24 (`specs/ap/batch-runners.md` R15); send what the job needs. Without the flag, `submit` on both runners and `collect` on `ap-batch-claude` refuse Academy paths (`collect` on `ap-batch-vertex` takes no `--academy` and does not check the output path). With or without it both refuse a path of another program that holds pupils' or the owner's data (studio, phone, learning), and a file with a name of Studio's list, wherever it lies (R18).
- Interactive Claude runs on `/root/.claude`, never on stage API keys; `anthropic-stage-key` stays on hold `act-rq-5803d722`.
- Many videos go through `ap-batch-vertex transcribe`, which keeps the ledger, not through `/usr/local/bin/ap-yt-transcribe`.

## Archives and Drive

- Idle data leaves this host with `scripts/ap-shelf` of `lifecycle-platform` (`specs/ap/shelf.md`), older archives lie with `ap-archive` (`specs/ap/archive.md`); both keep their own ledger. `ap-shelf` with `--apply` deletes here what it has fetched back from Drive and compared; `plan` only shows it.
- **Upload-only safety boundary**: the classes marked `upload_only` in `ap-archive` (`UPLOAD_ONLY_CLASSES`) are **upload-only** (`ap-archive` refuses `prune` with `upload_only_class`). Any other deletion of local files of an `upload_only` class, by whatever way, requires a passed offline GPG `check-restore` verification and an explicit `owner_word` (`act_class=deletion`). For the other archive classes, `prune` requires a `restorable` record (set by `check-restore`) and a granted `owner_word` (`act_class=deletion`) for the exact target.
- Verify remote object presence, checksum/size, and required recovery copy before deleting local files after offload. This is no permission: the `check-restore` and the `owner_word` above still apply.
- The shared OAuth client built into `rclone` stalls (`403`, `429`): use `gcloud storage` for bulk, or an OAuth `client_id` of the user's own.

## Safety boundaries

- Never print, log, commit, or write to store records any OAuth tokens, client secrets, service-account keys, `rclone` configs, or ADC files.
- Never modify, move, or delete external shared Drive/GCS folders without explicit user instruction in the current task.
