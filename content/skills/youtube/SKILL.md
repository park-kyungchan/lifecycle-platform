---
name: youtube
description: "Use when the user gives a youtube.com or youtu.be URL, or asks to transcribe, summarize or read the slides of a public YouTube video: audio and what the screen shows, through Vertex AI."
---

# YouTube

Vertex AI Gemini reads a public video by its URL, speech and screen together, without the bot check that stops `yt-dlp` on this server. It is paid from the cloud credits: about 0.30 USD for an hour of video. Only public URLs work. Never print or commit an access token or a credential.

| Need | Command |
| --- | --- |
| up to 30 minutes | `ap-yt-transcribe --url <URL> --out <file>`; `--prompt "<question>"` for an answer instead of a transcript; `--fps 0.25 --resolution high` for small code or formulas |
| longer | `python3 -I -B /root/.agents/skills/youtube/scripts/yt_transcribe_chunked.py --url <URL> --duration <seconds> --outdir <dir>` |
| many videos, or one for the corpus | `ap-batch-vertex transcribe`, which keeps the ledger; the skill [corpus-refresh](../corpus-refresh/SKILL.md) |
| only raw captions (`.vtt`) | `yt-dlp` on the PC, as [corpus-refresh](../corpus-refresh/SKILL.md) says |

- The length without a bot check, from the list of the channel: `yt-dlp --flat-playlist --print "%(id)s|%(duration)s" "https://www.youtube.com/@<handle>/videos"`. A watch URL answers 403 on this server.
- The driver for long videos makes one request for each 15 minutes, four at once, about 1.7 minutes for an hour of video. Leave the size: chunks of 30 minutes, or a temperature of 0.1, fall into loops of repetition that are paid for. It writes a file for each chunk, the whole as one Markdown file, `cost.jsonl` and a line `SUMMARY`; a second call goes on where the first one stopped.
- Times in the text are those of the whole video. Run it once in the background and wait for its end instead of polling. A transcript stays out of the corpus unless the user asks for it there.
