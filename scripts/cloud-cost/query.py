"""Read the real charges from Google's billing export and load host cloud-cost config/state paths.
Usage: query.py '<sql with {t}>'"""
import importlib.machinery
import importlib.util
import json
import os
import sys

DEFAULT_CONFIG = "/etc/agent-platform/cloud-cost.json"
DEFAULT_STATE_DIR = "/var/lib/agent-platform/cloud-cost"
DEFAULT_FEED_PATH = "/root/workspace/platforms/lifecycle-platform/scripts/ap-credit-feed"


def config_path(override=None):
    return override or os.environ.get("AP_CLOUD_COST_CONFIG") or DEFAULT_CONFIG


def state_dir_path(override=None):
    return override or os.environ.get("AP_CLOUD_COST_STATE_DIR") or DEFAULT_STATE_DIR


def load_config(path=None):
    p = config_path(path)
    try:
        with open(p, encoding="utf-8") as fh:
            cfg = json.load(fh)
    except (OSError, ValueError) as exc:
        raise RuntimeError(f"cloud-cost config unreadable ({p}): {exc}") from exc
    if not isinstance(cfg, dict):
        raise RuntimeError(f"cloud-cost config invalid ({p}): expected JSON object")
    for req in ("krw_per_usd", "vm", "credits", "reserve_krw", "vertex_ledger", "main_project", "vertex_service_id", "caps"):
        if req not in cfg:
            raise RuntimeError(f"cloud-cost config missing key: {req}")
    vm = cfg["vm"]
    if not isinstance(vm, dict) or not all(k in vm for k in ("name", "zone", "krw_per_hour", "disk_krw_per_day", "day_hours", "month_hours")):
        raise RuntimeError("cloud-cost config invalid: vm")
    if float(vm["disk_krw_per_day"]) <= 0 or float(vm["krw_per_hour"]) < 0 or float(vm.get("nat_krw_per_day", 0)) < 0:
        raise RuntimeError("cloud-cost config invalid: vm rates")
    credits = cfg["credits"]
    if not isinstance(credits, dict) or "trial" not in credits:
        raise RuntimeError("cloud-cost config invalid: credits.trial required")
    for key, c in credits.items():
        if not isinstance(c, dict) or not all(k in c for k in ("pool", "original_krw", "expires_at")):
            raise RuntimeError(f"cloud-cost config invalid: credits.{key}")
        if float(c["original_krw"]) <= 0 or not isinstance(c["expires_at"], str) or not c["expires_at"]:
            raise RuntimeError(f"cloud-cost config invalid: credits.{key} values")
    if not isinstance(cfg["caps"], list):
        raise RuntimeError("cloud-cost config invalid: caps")
    return cfg


def say(*args, file=None, end="\n"):
    """Write a message directly to the underlying fd, swallowing OSError so a full disk never aborts a run or exits 120."""
    stream = sys.stdout if file is None else file
    text = " ".join(str(a) for a in args) + end
    try:
        fd = stream.fileno()
    except (AttributeError, OSError, ValueError):
        try:
            stream.write(text)
            stream.flush()
        except OSError:
            pass
        return
    try:
        view = memoryview(text.encode("utf-8", errors="replace"))
        while view:
            n = os.write(fd, view)
            view = view[n:]
    except OSError:
        pass


def atomic_write_json(path, data):
    os.makedirs(os.path.dirname(os.path.abspath(path)), exist_ok=True)
    tmp = f"{path}.{os.getpid()}.tmp"
    with open(tmp, "w", encoding="utf-8") as fh:
        json.dump(data, fh)
    os.replace(tmp, path)


def feed():
    path = os.environ.get("AP_CREDIT_FEED_PATH") or DEFAULT_FEED_PATH
    loader = importlib.machinery.SourceFileLoader("credit_feed", path)
    spec = importlib.util.spec_from_loader("credit_feed", loader)
    m = importlib.util.module_from_spec(spec)
    loader.exec_module(m)
    m.RESULT_TABLE = "cloud_report_result"
    return m


def run(sql):
    m = feed()
    project = m.gcloud("config", "get-value", "project")
    token = m.gcloud("auth", "application-default", "print-access-token")
    table = "`%s.%s.%s`" % (project, m.DATASET, m.export_table(project, token))
    return m.bq(project, token, sql.replace("{t}", table))


if __name__ == "__main__":
    say(json.dumps(run(sys.argv[1]), ensure_ascii=False, default=str))
