# Talks without usable captions: local ASR, then a refine pass

1. On the local PC: `~/asr/.venv` (python 3.12, `faster-whisper`, `imageio-ffmpeg`, `numpy`); write `~/asr/asr-jobs.json` as a list of `{id, url, title, event, index, file}`.
2. Copy `scripts/asr.py` to `~/asr` and run 4 shards in parallel:
   `for k in 0 1 2 3; do THREADS=5 BEAM=1 ~/asr/.venv/bin/python ~/asr/asr.py medium.en $k/4 > ~/asr/log$k.txt 2>&1 & done`
   Override `ASR_ROOT` or `YTDLP` via env if paths differ. Output: `$ASR_ROOT/out/<id>.json`.
3. Copy the json files back; `python3 -I -B /root/.agents/skills/corpus-refresh/scripts/asr2raw.py <work-dir> <asr-out-dir>` writes `raw-captions/<id>.txt` (30 s chunks with `[MM:SS]`) and `<id>.meta.txt` (needs `captions/<id>.info.json`).
4. Refine each with a writer model following `references/talk-style.txt`: speakers only where named, recognition errors fixed only when certain and logged under `## Corrections log`, never summarized (`>= 90%` of the words). Validate in the corpus worktree: `python3 -I -B tools/talk_validate.py <refined.md> <raw.txt>` must print `"ok": true`.
5. Front matter: `transcript_source: asr`, `writer_model: <model id>`, `synthesized: [TL;DR, Outline, Key facts, Corrections log]`; place the raw ASR text under `palantir/raw/talks/<event>/<file>`; add the two manifest records and set the talk's `sources.jsonl` path; render (`python3 -I -B ci/check_palantir.py --render`); verify via `ap check "$WT" -- ./check` or GitHub `rust`.
