import datetime as dt, json, math


def open_micros(lines, through, now):
    """Sum Vertex ledger micros still unbilled after `through`: settles win over releases, else reserves newer than 3 days from `now`.
    A null or non-numeric settle falls back to reserve (then submitted) so an unpriced settle never undercounts spend.
    Returns (micros, unread, unpriced); an unreadable needed `at` counts as new enough."""
    def num(row):
        v = row.get("usd_micros") if row else None
        return v if isinstance(v, (int, float)) and not isinstance(v, bool) and (isinstance(v, int) or math.isfinite(v)) and v >= 0 else None

    def is_newer(row, cutoff):
        s = row.get("at")
        if not isinstance(s, str):
            return None
        try:
            t = dt.datetime.fromisoformat(s)
            if t.tzinfo is None:
                t = t.replace(tzinfo=dt.timezone.utc)
            return t.timestamp() > cutoff
        except (ValueError, TypeError, OverflowError, OSError):
            return None

    led, unread, unpriced, total = {}, 0, 0, 0
    for raw in lines:
        if not raw.strip():
            continue
        if "\ufffd" in raw:
            unread += 1
            continue
        try:
            d = json.loads(raw)
        except (ValueError, TypeError):
            unread += 1
            continue
        if not isinstance(d, dict):
            unread += 1
            continue
        rid, event = d.get("rid"), d.get("event")
        if not isinstance(rid, (str, int)) or isinstance(rid, bool) or (isinstance(rid, str) and not rid.strip()):
            unread += 1
            rid = ("no rid", unread)  # still money: counted alone
        if not isinstance(event, str) or not event:
            unread += 1
            continue
        led.setdefault(rid, {})[event] = d

    for e in led.values():
        if "settle" in e:
            fresh = is_newer(e["settle"], through)
            if fresh is None:
                unread += 1
                fresh = True
            if fresh:
                v = next((x for k in ("settle", "reserve", "submitted") if (x := num(e.get(k))) is not None), None)
                if v is None:
                    unpriced += 1
                else:
                    total += v
        elif "release" in e and "submitted" not in e:
            continue
        elif "reserve" in e:
            fresh = is_newer(e["reserve"], min(through, now - 3 * 86400))
            if fresh is None:
                unread += 1
                fresh = True
            if fresh:
                v = next((x for k in ("reserve", "submitted") if (x := num(e.get(k))) is not None), None)
                if v is None:
                    unpriced += 1
                else:
                    total += v
    return math.ceil(total), unread, unpriced
