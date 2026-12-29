#!/usr/bin/env -S python3 -I -B
"""Print the current work schema with ci/question_set/history.json merged in at version - 1."""
import json
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
DEFAULT_SCHEMA = ROOT / "ontology" / "work.schema.json"
DEFAULT_HISTORY = ROOT / "ci" / "question_set" / "history.json"


def merge_history(schema_path=DEFAULT_SCHEMA, history_path=DEFAULT_HISTORY):
    s = json.loads(Path(schema_path).read_text(encoding="utf-8"))
    h = json.loads(Path(history_path).read_text(encoding="utf-8"))
    for part in ("action_types", "functions"):
        target = s.setdefault(part, {})
        for name, spec in h.get(part, {}).items():
            target[name] = spec
    actions = list(h.get("action_types", {}))
    functions = list(h.get("functions", {}))
    for i, g in enumerate(s.get("grants", [])):
        role = g.get("role")
        if i == 0:
            g["functions"] = sorted(set(g.get("functions", [])) | set(functions))
        elif role == "lead":
            g["actions"] = sorted(set(g.get("actions", [])) | set(actions))
            g["functions"] = sorted(set(g.get("functions", [])) | set(functions))
        elif role == "dispatch":
            if "approve_unit_by_policy" in actions:
                g["actions"] = sorted(set(g.get("actions", [])) | {"approve_unit_by_policy"})
            g["functions"] = sorted(set(g.get("functions", [])) | set(functions))
    s["version"] = s["version"] - 1
    return s


def main(argv):
    schema_path = argv[1] if len(argv) > 1 else DEFAULT_SCHEMA
    history_path = argv[2] if len(argv) > 2 else DEFAULT_HISTORY
    sys.stdout.write(json.dumps(merge_history(schema_path, history_path), indent=1, ensure_ascii=False) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
