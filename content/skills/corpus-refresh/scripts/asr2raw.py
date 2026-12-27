"""Convert faster-whisper JSON outputs into raw-captions/<id>.txt and <id>.meta.txt."""
import json
import pathlib
import sys


def mmss(t: float) -> str:
    sec = int(t)
    h, m, s = sec // 3600, (sec % 3600) // 60, sec % 60
    return f"{h}:{m:02d}:{s:02d}" if h else f"{m:02d}:{s:02d}"


def main() -> int:
    if len(sys.argv) != 3:
        sys.stderr.write("usage: python3 -I -B asr2raw.py <work-dir> <asr-out-dir>\n")
        return 2
    uw = pathlib.Path(sys.argv[1])
    asr = pathlib.Path(sys.argv[2])
    with (uw / "asr-jobs.json").open(encoding="utf-8") as fh:
        jobs = {j["id"]: j for j in json.load(fh)}
    raw_dir = uw / "raw-captions"
    raw_dir.mkdir(parents=True, exist_ok=True)
    made = []
    for f in sorted(asr.glob("*.json")):
        with f.open(encoding="utf-8") as fh:
            d = json.load(fh)
        vid = d["id"]
        j = jobs.get(vid)
        if not j:
            continue
        with (uw / "captions" / f"{vid}.info.json").open(encoding="utf-8") as fh:
            info = json.load(fh)
        dur = info.get("duration") or d.get("duration") or 0
        ch = info.get("chapters") or []
        meta = [
            f"event: {j['event']}",
            f"index: {j['index']}",
            f"video_id: {vid}",
            f"title: {json.dumps(info.get('title') or j['title'], ensure_ascii=False)}",
            f"url: {j['url']}",
            f"duration: {mmss(dur)}",
            f"source: palantir/raw/talks/{j['event']}/{j['file']}",
            "VIDEO DESCRIPTION: " + (info.get("description") or "").strip(),
        ]
        if ch:
            meta.append("VIDEO CHAPTERS:")
            meta += [f"[{mmss(c['start_time'])}] {c['title']}" for c in ch]
        (raw_dir / f"{vid}.meta.txt").write_text("\n".join(meta) + "\n", encoding="utf-8")
        chunks, cur, buf = [], None, []
        for s in d["segments"]:
            if cur is None:
                cur = s["start"]
            buf.append(s["text"])
            if s["end"] - cur >= 30:
                chunks.append(f"[{mmss(cur)}] " + " ".join(buf))
                cur, buf = None, []
        if buf:
            chunks.append(f"[{mmss(cur)}] " + " ".join(buf))
        (raw_dir / f"{vid}.txt").write_text("\n".join(chunks) + "\n", encoding="utf-8")
        made.append(vid)
    print(len(made))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
