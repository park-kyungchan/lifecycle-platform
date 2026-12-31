#!/bin/bash
# Fetch English captions + info.json for the allowlisted YouTube channels (youtube/channels.yaml).
# Run on the local PC (YouTube bot-checks the VPS). No cookies are used for public captions.
# usage: bash ytsubs-channels.sh <dl-dir> <dateafter YYYYMMDD> [<de16-urls.txt>]
set -u
DL=${1:?dl dir}
AFTER=${2:?YYYYMMDD}
DE16=${3:-}
mkdir -p "$DL"
cd "$DL" || exit 1
Y=${YTDLP:-$HOME/.local/bin/yt-dlp}
# Original-language automatic track only: the translated 'en' track is what YouTube rate-limits (HTTP 429).
COMMON=(--ignore-errors --skip-download --ignore-no-formats-error --write-auto-subs --write-subs
  --sub-langs 'en-orig,en-US,en-GB' --sub-format vtt --write-info-json --no-simulate --no-overwrites
  --download-archive archive.txt --impersonate chrome
  --sleep-requests 2 --sleep-subtitles 6 --min-sleep-interval 4 --max-sleep-interval 9 -o '%(id)s.%(ext)s')
# Channels mirror lifecycle-corpus youtube/channels.yaml.
for ch in TheCloudXBerry aiDotEngineer palantirdevelopers; do
  "$Y" "${COMMON[@]}" --dateafter "$AFTER" --break-on-reject --match-filter '!is_live & !was_live' "https://www.youtube.com/@$ch/videos" >> fetch.log 2>&1
  echo "exit=$? $ch" >> fetch.log
done
[ -n "$DE16" ] && { "$Y" "${COMMON[@]}" -a "$DE16" >> fetch.log 2>&1; echo "exit=$? de16" >> fetch.log; }
# Second pass: uploader 'en' subtitles for videos that still have no English track.
for f in *.info.json; do
  [ -e "$f" ] || continue
  id=${f%.info.json}
  ls "$id".*.vtt >/dev/null 2>&1 || echo "https://www.youtube.com/watch?v=$id"
done > todo-en.txt
[ -s todo-en.txt ] && "$Y" --ignore-errors --skip-download --write-subs --sub-langs en --sub-format vtt --no-simulate --no-overwrites --impersonate chrome --sleep-requests 2 --sleep-subtitles 6 -o '%(id)s.%(ext)s' -a todo-en.txt >> fetch.log 2>&1
echo ALLDONE >> fetch.log
