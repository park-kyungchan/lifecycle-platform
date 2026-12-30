#!/usr/bin/env python3
"""Chunked multimodal YouTube transcriber (Vertex AI Gemini, ADC). CLI-agnostic, stdlib only.

For long videos (> ~30 min) that `ap-yt-transcribe` cannot do in one 300 s request.
Each chunk is one request with videoMetadata startOffset/endOffset; results are written per chunk
(resumable: an existing chunk file is skipped), then merged. Appends one JSON line per chunk to
<outdir>/cost.jsonl (tokens, seconds, estimated USD). Never prints credentials.

  yt_transcribe_chunked.py --url URL --duration 27603 --outdir DIR [--chunk-min 30]
        [--concurrency 4] [--only 1,2] [--fps 0.2] [--resolution medium] [--merge-only]
"""
import argparse, concurrent.futures, json, os, subprocess, sys, threading, time, urllib.error, urllib.request
from pathlib import Path

PRICING = {  # USD per 1M tokens (same table as ap-yt-transcribe)
    "gemini-3-flash-preview": {"video": 0.50, "audio": 1.00, "text": 0.50, "out": 3.00},
    "gemini-2.5-flash": {"video": 0.30, "audio": 1.00, "text": 0.30, "out": 2.50},
}
RES = {"low": "MEDIA_RESOLUTION_LOW", "medium": "MEDIA_RESOLUTION_MEDIUM", "high": "MEDIA_RESOLUTION_HIGH"}

PROMPT = """Transcribe the part of this YouTube video from {a} to {b} (absolute video time) into Markdown for a learner who follows the video's flow.

Rules:
1. Spoken content faithfully, in English, with ABSOLUTE `[H:MM:SS]` timestamps (counted from the start of the whole video, not of this clip) every ~30-60 seconds and at every topic change.
2. When code, a terminal, a slide, a diagram or a table is on screen, add an inline `[VISUAL @ H:MM:SS]` block with the visible code/text verbatim (code in fenced blocks) and, for diagrams, the labels and relations.
3. Do not invent anything not spoken or shown. Mark unclear words `[unclear]`.
4. Start with `## {a} - {b}` and output only the transcript.
"""

LOCK = threading.Lock()
MIN_SPLIT = 420  # seconds: do not split below 7 minutes


def env():
    e = dict(os.environ)
    if not e.get("GOOGLE_APPLICATION_CREDENTIALS") and Path("/root/.config/gcloud/application_default_credentials.json").exists():
        e["HOME"] = "/root"  # sessions of other CLIs may have another HOME (e.g. /root/.agy-accounts/a)
    return e


def gc(*a):
    p = subprocess.run(["gcloud", *a], text=True, capture_output=True, env=env())
    return p.stdout.strip() if p.returncode == 0 else ""


def hms(s):
    return f"{s // 3600}:{s % 3600 // 60:02d}:{s % 60:02d}"


def cost(model, u):
    r = PRICING.get(model, PRICING["gemini-3-flash-preview"])
    by = {}
    for d in u.get("promptTokensDetails") or []:
        k = str(d.get("modality", "TEXT")).upper()
        by[k] = by.get(k, 0) + int(d.get("tokenCount", 0))
    c = by.get("AUDIO", 0) * r["audio"] + (by.get("VIDEO", 0) + by.get("IMAGE", 0)) * r["video"] + by.get("TEXT", 0) * r["text"]
    out = int(u.get("candidatesTokenCount", 0)) + int(u.get("thoughtsTokenCount", 0))
    return by, out, round((c + out * r["out"]) / 1e6, 6)


def call(url, a, b, project, a_args, token):
    host = "https://aiplatform.googleapis.com"
    ep = f"{host}/v1/projects/{project}/locations/global/publishers/google/models/{a_args.model}:generateContent"
    payload = {"contents": [{"role": "user", "parts": [
        {"fileData": {"mimeType": "video/mp4", "fileUri": url},
         "videoMetadata": {"fps": a_args.fps, "startOffset": f"{a}s", "endOffset": f"{b}s"}},
        {"text": PROMPT.format(a=hms(a), b=hms(b))}]}],
        "generationConfig": {"temperature": 1.0, "maxOutputTokens": a_args.max_out, "mediaResolution": RES[a_args.resolution]}}
    req = urllib.request.Request(ep, json.dumps(payload).encode(), {
        "Authorization": f"Bearer {token}", "Content-Type": "application/json", "x-goog-user-project": project}, method="POST")
    with urllib.request.urlopen(req, timeout=a_args.timeout) as r:
        return json.loads(r.read().decode())


def looped(text):
    """Detect a degenerate repetition loop: the tail repeats one short line/phrase."""
    tail = text[-2000:]
    return len(tail) > 1000 and len(set(tail.split())) < 25


def run_range(a, url, s, e, project, token_box, out, n):
    """Transcribe [s,e); on MAX_TOKENS or a repetition loop split in halves (recursively). None = hard failure."""
    d = None
    for attempt in range(a.retries + 1):
        t0 = time.monotonic()
        try:
            d = call(url, s, e, project, a, token_box["token"])
            break
        except urllib.error.HTTPError as ex:
            body = ex.read().decode("utf-8", "replace")[:400]
            with LOCK:
                print(f"chunk {n} [{s},{e}) http {ex.code}: {body}", file=sys.stderr, flush=True)
            if ex.code == 401:
                with LOCK:
                    token_box["token"] = gc("auth", "application-default", "print-access-token")
            if ex.code in (400, 403, 404) or attempt == a.retries:
                return None
        except Exception as ex:  # timeout / network
            with LOCK:
                print(f"chunk {n} [{s},{e}) error {type(ex).__name__}", file=sys.stderr, flush=True)
            if attempt == a.retries:
                return None
        time.sleep(10 * (attempt + 1))
    sec = round(time.monotonic() - t0, 1)
    cands = d.get("candidates") or []
    parts = (cands[0].get("content", {}).get("parts") or []) if cands else []
    text = "\n".join(p.get("text", "") for p in parts if "text" in p)
    finish = cands[0].get("finishReason") if cands else None
    by, otok, usd = cost(a.model, d.get("usageMetadata", {}))
    bad = finish != "STOP" or not text.strip() or looped(text)
    rec = {"chunk": n, "start": s, "end": e, "seconds": sec, "prompt_by_modality": by, "output_tokens": otok,
           "usd": usd, "finish": finish, "rejected": bad}
    with LOCK:
        with open(out / "cost.jsonl", "a") as c:
            c.write(json.dumps(rec) + "\n")
        print(json.dumps(rec), flush=True)
    if not bad:
        return text
    if e - s <= MIN_SPLIT:
        with LOCK:
            print(f"chunk {n} [{s},{e}): rejected ({finish}) and too short to split", file=sys.stderr, flush=True)
        return None
    mid = (s + e) // 2
    left = run_range(a, url, s, mid, project, token_box, out, n)
    right = run_range(a, url, mid, e, project, token_box, out, n) if left is not None else None
    return None if right is None else left + "\n\n" + right


def summarize(out):
    cf = out / "cost.jsonl"
    if not cf.exists():
        return {}
    rows = [json.loads(l) for l in cf.read_text().splitlines() if l.strip()]
    audio = sum(r.get("prompt_by_modality", {}).get("AUDIO", 0) for r in rows)
    video = sum(r.get("prompt_by_modality", {}).get("VIDEO", 0) for r in rows)
    text = sum(r.get("prompt_by_modality", {}).get("TEXT", 0) for r in rows)
    out_tok = sum(r.get("output_tokens", 0) for r in rows)
    sec = round(sum(r.get("seconds", 0) for r in rows), 1)
    usd = round(sum(r.get("usd", 0) for r in rows), 4)
    rejected = sum(1 for r in rows if r.get("rejected") or r.get("finish") != "STOP")
    return {
        "calls": len(rows), "rejected": rejected,
        "prompt_audio": audio, "prompt_video": video, "prompt_text": text,
        "output_tokens": out_tok, "api_seconds": sec, "total_usd": usd,
    }


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--url", required=True)
    ap.add_argument("--duration", type=int, required=True, help="video length in seconds")
    ap.add_argument("--outdir", required=True)
    ap.add_argument("--chunk-min", type=int, default=15, help="minutes per chunk (default 15; 30-min dense coding chunks trigger loops)")
    ap.add_argument("--start-sec", type=int, default=0, help="optional start offset in seconds (default 0)")
    ap.add_argument("--concurrency", type=int, default=4, help="parallel chunk requests (default 4)")
    ap.add_argument("--only", default="", help="comma list of 1-based chunk numbers")
    ap.add_argument("--fps", type=float, default=0.2)
    ap.add_argument("--resolution", choices=list(RES), default="medium")
    ap.add_argument("--model", default="gemini-3-flash-preview")
    ap.add_argument("--timeout", type=int, default=900)
    ap.add_argument("--retries", type=int, default=2)
    ap.add_argument("--max-out", type=int, default=32000, help="output token cap per request (bounds a degenerate loop)")
    ap.add_argument("--merge-only", action="store_true")
    a = ap.parse_args()

    out = Path(a.outdir); out.mkdir(parents=True, exist_ok=True)
    step = a.chunk_min * 60
    chunks = [(i + 1, s, min(s + step, a.duration)) for i, s in enumerate(range(a.start_sec, a.duration, step))]
    only = {int(x) for x in a.only.split(",") if x}
    t_wall = time.monotonic()
    failed = False
    if not a.merge_only:
        project = gc("config", "get-value", "project")
        token = gc("auth", "application-default", "print-access-token")
        if not project or not token:
            print("error: no gcloud project or ADC (HOME=/root has ~/.config/gcloud)", file=sys.stderr); return 2
        token_box = {"token": token}
        todo = [(n, s, e) for n, s, e in chunks if (not only or n in only) and not (out / f"chunk-{n:02d}.md").exists()]

        def work(item):
            n, s, e = item
            r = run_range(a, a.url, s, e, project, token_box, out, n)
            if r is None:
                return False
            (out / f"chunk-{n:02d}.md").write_text(r + "\n", encoding="utf-8")
            return True

        workers = max(1, min(a.concurrency, len(todo) or 1))
        with concurrent.futures.ThreadPoolExecutor(max_workers=workers) as ex:
            for ok in ex.map(work, todo):
                if not ok:
                    failed = True
    have = [out / f"chunk-{n:02d}.md" for n, _, _ in chunks if (out / f"chunk-{n:02d}.md").exists()]
    (out / "merged.md").write_text(f"# {a.url}\n\nchunks {len(have)}/{len(chunks)}\n\n" + "\n".join(p.read_text() for p in have), encoding="utf-8")
    summary = summarize(out)
    summary["wall_seconds"] = round(time.monotonic() - t_wall, 1)
    summary["chunks_done"] = f"{len(have)}/{len(chunks)}"
    print(f"merged {len(have)}/{len(chunks)} -> {out/'merged.md'}")
    print("SUMMARY " + json.dumps(summary), flush=True)
    return 1 if failed else 0


if __name__ == "__main__":
    sys.exit(main())
