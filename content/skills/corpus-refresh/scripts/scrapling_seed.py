"""Fetch Anthropic pages with Scrapling and seed refresh_all.py's HTTP cache."""
import datetime
import hashlib
import json
import pathlib
import sys
import time


def main() -> int:
    if len(sys.argv) < 3:
        sys.stderr.write("usage: <scrapling-python> -I -B scrapling_seed.py <cache-dir> <url> [<url> ...]\n")
        return 2
    from scrapling.fetchers import Fetcher

    cache = pathlib.Path(sys.argv[1]) / "anthropic" / "raw"
    cache.mkdir(parents=True, exist_ok=True)
    urls = sys.argv[2:]
    for idx, url in enumerate(urls):
        r = Fetcher.get(url, stealthy_headers=False, follow_redirects=True, timeout=60)
        body = r.body if isinstance(r.body, bytes) else str(r.body).encode("utf-8")
        dest = cache / (hashlib.sha256(url.encode("utf-8")).hexdigest()[:20] + ".html")
        print(r.status, r.url, len(body))
        if r.status == 200:
            dest.write_bytes(body)
            meta = {
                "url": url,
                "status": r.status,
                "final": r.url,
                "content_type": (r.headers or {}).get("content-type", ""),
                "bytes": len(body),
                "sha256": hashlib.sha256(body).hexdigest(),
                "fetched_at": datetime.datetime.now(datetime.timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
            }
            dest.with_name(dest.name + ".meta.json").write_text(json.dumps(meta) + "\n", encoding="utf-8")
        if idx + 1 < len(urls):
            time.sleep(1.2)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
