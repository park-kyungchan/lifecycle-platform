#!/usr/bin/env bash
# Deterministic evidence for a design session: journals of every ap-*/ont-* unit (services and transient scopes), the check,
# merge and storage ledgers and the last delivery. A unit's description is cut from every journal line (a scope's is its
# whole command line).
# Usage: journal-extract.sh <out-dir> [hours, default 96]. Reads only; writes only under <out-dir>.
set -euo pipefail
out=${1:?out dir}; hours=${2:-96}
mkdir -p "$out/journal"
# On every line systemd writes, cut " - <description>" after an ap-* or ont-* unit name.
nodesc() { sed -E '/ systemd\[[0-9]+\]: / s/( (ap|ont)-[^ ]+\.(service|scope|timer|slice|socket|target)) - .*$/\1/'; }
for u in $(systemctl list-units 'ap-*.service' 'ont-*.service' --all --no-pager --plain --no-legend | awk '{print $1}'); do
  journalctl -u "$u" --since "-${hours}h" -o short-iso --no-pager 2>/dev/null | nodesc > "$out/journal/$u.log" || true
done
journalctl -u 'ap-*' -u 'ont-*' --since "-${hours}h" -o short-iso --no-pager 2>/dev/null | nodesc \
  | grep -E "ap-use-check-|ap-run-|ap-unit-|ap-check-|Failed to start|Main process exited|failed with result|reached runtime time limit" > "$out/journal/_transient-and-failures.log" || true
cp /var/lib/agent-platform/checks.jsonl /var/lib/agent-platform/merge-requests.jsonl /var/lib/agent-platform/storage-check.jsonl "$out/" 2>/dev/null || true
cp /var/lib/agent-platform/deliver/last.json "$out/deliver-last.json" 2>/dev/null || true
# Never print unit descriptions to a model: a scope's description is its whole command line.
systemctl list-units 'ap-*' 'ont-*' --all --no-pager --plain --no-legend | awk '{print $1, $2, $3, $4}' > "$out/units-all.txt" || true
wc -c "$out"/journal/* | sort -n | tail -8
