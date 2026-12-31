# Drops the clean file cache of the check account's own build files on the PC; changes no file, needs no rights.
# WSL gives the freed pages back to Windows (2026-12-26T09:12Z: cache 5,034 -> 4,144 MB in 7 s, Windows 1,274 -> 2,346 MB free).
import os
import time


def mem():
    d = {l.split(":")[0]: int(l.split()[1]) // 1024 for l in open("/proc/meminfo")}
    return {k: d[k] for k in ("MemFree", "Cached")}


t = time.time()
b = mem()
n = 0
for top in ("targets", "trees", "bun-cache", "cargo-home", "repos", "tmp"):
    r = os.path.expanduser("~/work/ap-checks/" + top)
    for dp, dn, fn in os.walk(r):
        for f in fn:
            p = os.path.join(dp, f)
            try:
                if os.path.islink(p) or os.path.getsize(p) < 65536:
                    continue
                fd = os.open(p, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
                try:
                    os.posix_fadvise(fd, 0, 0, os.POSIX_FADV_DONTNEED)
                    n += 1
                finally:
                    os.close(fd)
            except OSError:
                pass
a = mem()
print("cache", b["Cached"], "->", a["Cached"], "MB", n, "files", round(time.time() - t, 1), "s")
