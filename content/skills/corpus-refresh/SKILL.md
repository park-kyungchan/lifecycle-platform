---
name: corpus-refresh
description: >-
  Refresh the reference corpus (lifecycle-corpus, installed at /root/workspace/external/reference-docs)
  from its upstream sources: Palantir (docs, announcements, blog, talks), Anthropic (news,
  research, engineering, claude.com resources, claude.dev blog), and allowlisted YouTube channels
  (youtube/channels.yaml). Use when the user asks to refresh, update, re-sync or check for new
  pages, posts or videos in palantir/, anthropic/ or youtube/ (e.g. "corpus refresh", "팔란티어 문서
  갱신", "앤트로픽 새 글 반영", "유튜브 자막 갱신"). Not for answering questions from the corpus
  (use its START.md).
---

# Corpus refresh

Every step is a shell command usable by any coding CLI. Source of truth for tools and contracts lives in `lifecycle-corpus` (`specs/refresh.md`, `designs/refresh.md`, `specs/youtube.md`).

## 0. Before you start
- Repository: `/root/workspace/external/reference-docs` (GitHub `park-kyungchan/lifecycle-corpus`, **PUBLIC**: zero credentials, cookies, private IPs, SSH keys, or personal data). Work in a git worktree on a new branch from `origin/main`, never in the installed checkout.
- Cache dir outside the repo, fresh per run: `CACHE=~/.cache/corpus-refresh/$(date -u +%Y%m%d)`.
- Merging needs the user's word for this run (an order to refresh something covers what it names; otherwise stop at an open PR). Review is always a fresh Opus 5.6 run that did not write the change (`content/AGENTS.md`), then the merge train (`BUILD-AND-DELIVERY.md`), never `--admin`.

## 1. Delta first (no writes)
```bash
WT=/tmp/corpus-refresh-wt
git -C /root/workspace/external/reference-docs fetch -q
git -C /root/workspace/external/reference-docs worktree add -b refresh/$(date -u +%Y%m%d) "$WT" origin/main
cd "$WT"
python3 -I -B tools/refresh_all.py --cache "$CACHE" --dry-run
python3 -I -B tools/refresh_all.py --cache "$CACHE" --source palantir-docs --source anthropic --dry-run
```
- Sources: `palantir-docs`, `palantir-blog`, `palantir-talks` (report only), `anthropic`, `youtube` (reads `--dl` dirs).
- **Delta-first default**: `anthropic` checks `lastmod > copied`, `palantir-docs` checks new/uncopied; summary prints `; not compared: N` when copies were skipped. Pass `--recheck` only for a periodic full crawl (1 req/s).
- To inspect changed copies before applying, run **without** `--dry-run` or `--apply` (fetches and converts into `$CACHE/<source>/plan.jsonl`; add `--limit N` to sample). Passing `--dry-run` skips conversion.
- Failed requests: listing errors (sitemap, feed, nav) abort in two-phase `discover` before any fetch or apply; per-page transient failures (non-zero curl, `None`, 429, 5xx, truncated Wayback HTML, no-post snapshot, conversion exception) are never kept cached, stay `state: "failed", retryable: True` in `plan.jsonl`, and exit `1` so the next online run invalidates and retries them.
- Drop a dry-run-only worktree with `git -C /root/workspace/external/reference-docs worktree remove "$WT"`.

## 2. Apply pages and posts
```bash
python3 -I -B tools/refresh_all.py --cache "$CACHE" --source palantir-docs --source palantir-blog --source anthropic --apply
python3 -I -B tools/rebase.py
```
- `refresh_all.py --apply` renders every root it wrote to (and does not run `./check`). Run `tools/rebase.py` afterward for `palantir` routes whose quoted lines moved, and re-confirm what it lists.
- Changed copies go through `tools/refresh.py --root palantir|anthropic` (old copy kept in `<root>/raw/superseded/`, row appended to `changes.jsonl`). Upstream-removed pages are reported, never deleted; decide in the PR.
- Update any registries the change touches (`<root>/index/conflicts.jsonl`, `aliases.jsonl`, decisions/routes).

### Single page or Scrapling fetch
- Named URL(s) only (`--source` is required and must be exactly one of `palantir-docs`, `palantir-blog`, `anthropic`; cannot be combined with `--step` or `--no-recheck`; writes `complete: false` in `listing.json` so a follow-up `--step diff` never marks other pages `removed`):
  ```bash
  python3 -I -B tools/refresh_all.py --cache "$CACHE" --source <source> --url <url>
  ```
  Inspect the plan, then rerun with `--apply`.
- When Scrapling is needed (seeds `anthropic/raw` only), use the host's Scrapling interpreter (`SCRAPLING_PYTHON`) and preview **without** `--dry-run` or `--apply` so conversion runs:
  ```bash
  "${SCRAPLING_PYTHON:-<scrapling-python>}" -I -B /root/.agents/skills/corpus-refresh/scripts/scrapling_seed.py "$CACHE" <url> [<url> ...]
  python3 -I -B tools/refresh_all.py --cache "$CACHE" --source anthropic --url <url>
  ```
  Compare the fetched publisher Markdown against `$CACHE/anthropic/out/<copy-path>` directly (for `claude.dev` posts, fetch `<url without trailing slash>.md` and strip YAML front matter; `tools/compare_words.py` is not shipped in `lifecycle-corpus`). If a sitemap URL is missing from discovery, check `SCOPE` in `tools/refresh/anthropic.py`.

## 3. Talks (Palantir) — manual
- `python3 -I -B tools/refresh_all.py --cache "$CACHE" --source palantir-talks --dry-run` lists new individual session videos by playlist (no livestreams).
- **By length** (same rule as Section 4): videos `<= 60 min` take the multimodal path under the spending rule below; videos `> 60 min` take free captions on the local PC (`yt-dlp`, `--sub-langs en-orig`). Local ASR is retired (Helium gate passed `2026-12-27`).
- Format refined talk files following `references/talk-style.txt` and check front matter keys, required headings, monotonic timestamps, `>= 90%` word retention, and `## Corrections log` (`tools/talk_validate.py` is not shipped in `lifecycle-corpus`). If neither multimodal nor captions work, record the video as left; never guess.

## 4. YouTube channels
Scope and allowlist live in `youtube/channels.yaml` (no livestreams): `cloudxberry` (`@TheCloudXBerry`, from `2026-06-05`), `aidotengineer` (`@aiDotEngineer`, from `2026-06-05`), and `palantirdev` (`@palantirdevelopers`, from `2024-01-01`).
- **Rule by video length** (approved `2026-12-27`):
  - **`<= 60 min`**: multimodal (audio + slides) under the single programmatic spending rule: (1) model admitted in `/etc/agent-platform/policy.json`, (2) reserved and settled in `/var/lib/agent-platform/api/vertex-ledger.jsonl`, (3) 90% credit gate open, and (4) `>= 30,000 KRW` remaining before 90% after reservation. Use the installed `ap-batch-vertex transcribe` runner (`LP #1218`, `specs/ap/batch-runners.md` R17; ledger `source: "ap-yt-transcribe"`). Do **not** run bulk calls with the unmanaged legacy `/usr/local/bin/ap-yt-transcribe`.
  - **`> 60 min`**: free captions only (no paid multimodal run unless the owner names the video).
  - For videos longer than ~30 min with an approved multimodal override, use the `youtube` skill's chunked driver. Learner-only transcripts stay outside the corpus.
- **Raw WebVTT caption path (local PC; YouTube bot-checks the VPS)**:
  1. Locate the PC peer via `tailscale status` and use an SSH user/key supplied by the user (or `hosts` in `/etc/agent-platform/policy.json`, keeping SSH host-key checking and the Tailscale boundary). Never use cookies.
  2. Copy `/root/.agents/skills/corpus-refresh/scripts/ytsubs-channels.sh` to the PC and run:
     `bash ytsubs-channels.sh ~/ytsubs <YYYYMMDD> [de16-urls.txt]` (wait for `ALLDONE` in `~/ytsubs/fetch.log`).
  3. Copy the dl dir back and run in the worktree:
     ```bash
     python3 -I -B tools/youtube_build.py <dl-dir> [<dl-dir> ...] [--de16 <file>]
     ```
     (or `python3 -I -B tools/refresh_all.py --cache "$CACHE" --source youtube --dl <dl-dir> [--de16 <file>] --dry-run`, then `--apply`). `--de16` is optional (falls back to kept lines of `youtube/README.md`); existing in-scope multimodal transcripts, captionless rows, and kept README lines are preserved when absent from `--dl`, while invalid, duplicate, or unparseable transcripts fail loudly instead of being overwritten or deleted.

## 5. Finish, review, merge
- After manual edits only: `python3 -I -B ci/check_palantir.py --render && python3 -I -B ci/check_anthropic.py --render`.
- Stage new files (`git add`), then regenerate `SHA256SUMS` (NUL-safe):
  ```bash
  git ls-files -z | grep -zvx SHA256SUMS | LC_ALL=C sort -z | xargs -0 sha256sum > SHA256SUMS
  ```
- Do not run full `./check` directly on the 2-CPU VPS; use `ap check "$WT" -- ./check` or let GitHub `rust` run it.
- Commit, push, and open a PR (`gh pr create`) with a `Ran:` line. Once `rust` passes, run a fresh Opus 5.6 review (`--author-model` is required):
  ```bash
  /root/.agents/skills/lead/scripts/lead-review <n> --clone "$WT" --repo park-kyungchan/lifecycle-corpus --intent <key> --goal-file <file> --author-model <model> --dir <task-dir>
  ```
- Submit via `ap merge request < request.json` (required fields: see `BUILD-AND-DELIVERY.md`). Do not run manual `git merge --ff-only` in the installed checkout; delivery handles it.

## 6. Search visibility & report
- **Search visibility**: merging a refresh does not rebuild the sealed corpus release. Until a new release is built, newly merged files are invisible to `--hybrid` (SQLite/PG) and capped at 2 hits in default offline FTS; use `python3 -I -B tools/find.py --scan` for full recall.
- Report per source: new / changed / removed / not compared, files written, left items (with reason), PR number, merged commit, and check line. Never read held-out evaluation sets located outside the repository.

## Why fetch paths fail
| Host / path | What fails | What works |
| --- | --- | --- |
| `blog.palantir.com` (Medium) | curl 403; stealth redirect loop | Wayback `id_` snapshot + RSS feed |
| `www.palantir.com/docs` | sitemap capped at 5,000 URLs | docs navigation (`navBarProps`, `sidebarNavProps`) |
| `anthropic.com`, `claude.com`, `claude.dev` | `claude.com` lacks `<lastmod>` | delta-first default; `--recheck` for full crawl |
| YouTube from VPS | bot check even with cookies | local PC residential IP, no cookies (or approved Vertex) |
| YouTube translated `en` track | HTTP 429 after a few hundred calls | `en-orig` first, uploader `en` second pass |
| YouTube audio / captions unavailable | format or captions unavailable | record as left; do not guess |
| Local ASR (`faster-whisper`) | retired after Helium multimodal gate passed | `<= 60 min`: multimodal under spending rule; `> 60 min`: free captions |
