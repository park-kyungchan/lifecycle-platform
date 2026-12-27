"""Sharded local CPU transcription via faster-whisper on the local PC."""
import json
import os
import pathlib
import subprocess
import sys
import time


def main() -> int:
    from faster_whisper import WhisperModel
    import imageio_ffmpeg
    import numpy as np

    root = pathlib.Path(os.environ.get("ASR_ROOT", str(pathlib.Path.home() / "asr")))
    jobs_path = root / "asr-jobs.json"
    with jobs_path.open(encoding="utf-8") as fh:
        jobs = json.load(fh)
    model_name = sys.argv[1] if len(sys.argv) > 1 else "medium.en"
    shard = sys.argv[2] if len(sys.argv) > 2 else "0/1"
    k, n = map(int, shard.split("/"))
    threads = int(os.environ.get("THREADS", "20"))
    beam = int(os.environ.get("BEAM", "1"))
    model = WhisperModel(model_name, device="cpu", compute_type="int8", cpu_threads=threads)
    yt = os.environ.get("YTDLP", str(pathlib.Path.home() / ".local" / "bin" / "yt-dlp"))
    audio_dir = root / "audio"
    out_dir = root / "out"
    audio_dir.mkdir(parents=True, exist_ok=True)
    out_dir.mkdir(parents=True, exist_ok=True)
    ff = imageio_ffmpeg.get_ffmpeg_exe()

    for i, job in enumerate(jobs):
        vid = job["id"]
        if i % n != k:
            continue
        out = out_dir / f"{vid}.json"
        if out.exists():
            continue
        aud = [p for p in audio_dir.glob(vid + ".*") if not p.name.endswith(".json")]
        if not aud:
            r = subprocess.run(
                [yt, "-q", "--no-warnings", "-f", "bestaudio",
                 "-o", str(audio_dir / "%(id)s.%(ext)s"),
                 "--write-info-json", job["url"]],
                capture_output=True, text=True,
            )
            aud = [p for p in audio_dir.glob(vid + ".*") if not p.name.endswith(".json")]
            if not aud:
                print("DLFAIL", vid, r.stderr[-300:], flush=True)
                continue
        t0 = time.time()
        try:
            pcm = subprocess.run(
                [ff, "-nostdin", "-loglevel", "error", "-i", str(aud[0]),
                 "-f", "s16le", "-ac", "1", "-ar", "16000", "-"],
                capture_output=True, check=True,
            ).stdout
            audio = np.frombuffer(pcm, np.int16).astype(np.float32) / 32768.0
            segs, info = model.transcribe(audio, language="en", vad_filter=True, beam_size=beam)
            payload = {
                "id": vid,
                "model": model_name,
                "duration": info.duration,
                "segments": [
                    {"start": round(s.start, 2), "end": round(s.end, 2), "text": s.text.strip()}
                    for s in segs
                ],
            }
            with out.open("w", encoding="utf-8") as fh:
                json.dump(payload, fh)
            print("OK", vid, round(info.duration), "s audio in", round(time.time() - t0), "s", flush=True)
        except (subprocess.CalledProcessError, OSError, RuntimeError) as exc:
            print("FAIL", vid, exc, flush=True)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
