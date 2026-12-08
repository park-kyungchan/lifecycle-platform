#!/usr/bin/env bash
# Test of scripts/install-content.sh in temporary directories: install, a second install, rollback,
# a damaged kept copy, a failure in the middle of the swap, and the refusals. Run by ./check (content part).
set -uo pipefail
script=${1:-$(cd "$(dirname "$0")" && pwd -P)/install-content.sh}
t=$(mktemp -d); trap 'rm -rf -- "$t"' EXIT
r=$t/repo; mkdir -p "$r/scripts" "$r/content/runtime-references" "$r/content/skills/x"
cp "$script" "$r/scripts/install-content.sh"
cd "$r" && git init -q . && git config user.email t@example.invalid && git config user.name t
sums() { (cd "$r/content" && find . -type f ! -name SHA256SUMS | sed 's|^\./||' | sort | xargs sha256sum > SHA256SUMS); }
commit() { sums; git add -A; git commit -q -m "$1"; git update-ref refs/remotes/origin/main HEAD; git rev-parse HEAD; }
tree() { (cd "$1" && find . -type f ! -path './.new-*' ! -path './.old-*' | sort | xargs sha256sum 2>/dev/null | sha256sum | cut -c1-16); }
echo one > content/AGENTS.md; echo ref1 > content/runtime-references/A.md; echo skill1 > content/skills/x/SKILL.md
c1=$(commit one)
export AP_CONTENT_DST=$t/dst AP_CONTENT_BACKUP_DIR=$t/bk
fails=0; ok() { echo "ok   $1"; }; bad() { echo "FAIL $1"; fails=$((fails+1)); }
inst() { bash "$r/scripts/install-content.sh" "$@" > "$t/out" 2> "$t/err"; }
inst install "$c1"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(cat "$t/dst/skills/x/SKILL.md")" = skill1 ] && ! ls -d "$t/dst"/.new-* "$t/dst"/.old-* > /dev/null 2>&1; } && ok "first install into an empty target" || bad "first install rc=$rc $(cat "$t/err")"
h1=$(tree "$t/dst")
echo two > content/AGENTS.md; mkdir -p content/skills/y; echo skill-y > content/skills/y/SKILL.md
c2=$(commit two); inst install "$c2"; rc=$?
tar2=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] && [ "$(cat "$t/dst/AGENTS.md")" = two ] && [ -f "$t/dst/skills/y/SKILL.md" ] && [ -f "$tar2" ]; } && ok "second install replaces and keeps a copy" || bad "second install rc=$rc"
h2=$(tree "$t/dst")
# a damaged kept copy is refused and nothing changes.
cp "$tar2" "$t/bad.tar"; cp "$tar2.sha256" "$t/bad.tar.sha256"; sed -i "s|$(basename "$tar2")|bad.tar|" "$t/bad.tar.sha256"; cp "$tar2.paths" "$t/bad.tar.paths"; echo x >> "$t/bad.tar"
inst rollback "$t/bad.tar"; rc=$?
{ [ "$rc" -eq 2 ] && [ "$(tree "$t/dst")" = "$h2" ]; } && ok "damaged kept copy refused, target unchanged" || bad "damaged copy rc=$rc"
# rollback puts the first install back; the skill the second install added is gone.
inst rollback "$tar2"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(tree "$t/dst")" = "$h1" ] && [ ! -e "$t/dst/skills/y" ]; } && ok "rollback restores the previous bytes" || bad "rollback rc=$rc $(cat "$t/err")"
# a failure in the middle of the swap restores what was already moved.
rm -rf "$t/dst2"; mkdir -p "$t/dst2/runtime-references"; echo old > "$t/dst2/AGENTS.md"; echo oldref > "$t/dst2/runtime-references/A.md"; echo not-a-directory > "$t/dst2/skills"
hb=$(tree "$t/dst2"); AP_CONTENT_DST=$t/dst2 inst install "$c2"; rc=$?
{ [ "$rc" -eq 1 ] && [ "$(tree "$t/dst2")" = "$hb" ] && grep -q '^install_failed_restored@' "$t/err"; } && ok "failed swap restores the target" || bad "failed swap rc=$rc $(cat "$t/err")"
# a path moves into the recovery list only after its move succeeded: a failing move of an EXISTING path
# (injected by a wrapper of mv on PATH) must leave that path where it was.
mkdir -p "$t/fakebin"; printf '#!/bin/sh\nif printf "%%s" "$*" | grep -Eq -- "$FAIL_MV_RE"; then exit 1; fi\nexec /bin/mv "$@"\n' > "$t/fakebin/mv"; chmod +x "$t/fakebin/mv"
rm -rf "$t/dst3"; AP_CONTENT_DST=$t/dst3 inst install "$c2"; hb=$(tree "$t/dst3")
echo five > content/AGENTS.md; c5=$(commit five)
PATH="$t/fakebin:$PATH" FAIL_MV_RE="dst3/runtime-references [^ ]*/\.old-" AP_CONTENT_DST=$t/dst3 inst install "$c5"; rc=$?
{ [ "$rc" -eq 1 ] && [ "$(tree "$t/dst3")" = "$hb" ] && [ -d "$t/dst3/runtime-references" ]; } && ok "failed move of an existing path leaves it in place" || bad "failed old move rc=$rc $(cat "$t/err")"
# a rollback that fails in the middle puts the target back as it was before the rollback.
AP_CONTENT_DST=$t/dst3 inst install "$c5"; tar5=$(sed -n 's/.*backup=//p' "$t/out"); hb=$(tree "$t/dst3")
PATH="$t/fakebin:$PATH" FAIL_MV_RE="/\.new-[^ ]*/runtime-references " AP_CONTENT_DST=$t/dst3 inst rollback "$tar5"; rc=$?
{ [ "$rc" -eq 1 ] && [ "$(tree "$t/dst3")" = "$hb" ] && grep -q '^rollback_failed_restored@' "$t/err"; } && ok "failed rollback restores the target" || bad "failed rollback rc=$rc $(cat "$t/err")"
# a skill the content no longer names is removed; a skill this installer never installed stays; rollback brings the retired one back.
mkdir -p "$t/dst3/skills/third-party"; echo theirs > "$t/dst3/skills/third-party/SKILL.md"
git rm -q -r content/skills/y; c6=$(commit six); AP_CONTENT_DST=$t/dst3 inst install "$c6"; rc=$?; tar6=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] && [ ! -e "$t/dst3/skills/y" ] && [ -f "$t/dst3/skills/x/SKILL.md" ] && [ -f "$t/dst3/skills/third-party/SKILL.md" ]; } && ok "retired skill removed, foreign skill kept" || bad "retired skill rc=$rc $(cat "$t/err")"
AP_CONTENT_DST=$t/dst3 inst rollback "$tar6"; rc=$?
{ [ "$rc" -eq 0 ] && [ -f "$t/dst3/skills/y/SKILL.md" ] && [ -f "$t/dst3/skills/third-party/SKILL.md" ] && grep -qx 'skills/y' "$t/dst3/.content-paths"; } && ok "rollback brings the retired skill back" || bad "rollback of retirement rc=$rc $(cat "$t/err")"
# a previous path that is a relative symbolic link survives install and rollback as that link.
rm -rf "$t/dst4"; mkdir -p "$t/dst4"; echo linked > "$t/original.md"; ln -s ../original.md "$t/dst4/AGENTS.md"
AP_CONTENT_DST=$t/dst4 inst install "$c6"; rc=$?; tar7=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] && [ ! -L "$t/dst4/AGENTS.md" ]; } || bad "install over a link rc=$rc $(cat "$t/err")"
AP_CONTENT_DST=$t/dst4 inst rollback "$tar7"; rc=$?
{ [ "$rc" -eq 0 ] && [ -L "$t/dst4/AGENTS.md" ] && [ "$(readlink "$t/dst4/AGENTS.md")" = ../original.md ] && [ "$(cat "$t/dst4/AGENTS.md")" = linked ]; } && ok "relative symbolic link restored by rollback" || bad "link rollback rc=$rc $(ls -la "$t/dst4" | tr '\n' ' ')"
# only the latest kept copy rolls back: an older one would leave a later install's skill in place and unowned.
rm -rf "$t/dst5"; AP_CONTENT_DST=$t/dst5 inst install "$c6"; tara=$(sed -n 's/.*backup=//p' "$t/out")
mkdir -p content/skills/z; echo z > content/skills/z/SKILL.md; c7=$(commit seven)
AP_CONTENT_DST=$t/dst5 inst install "$c7"; tarb=$(sed -n 's/.*backup=//p' "$t/out"); hb=$(tree "$t/dst5")
AP_CONTENT_DST=$t/dst5 inst rollback "$tara"; rc=$?
{ [ "$rc" -ne 0 ] && [ "$(tree "$t/dst5")" = "$hb" ] && grep -q 'rollback_not_latest' "$t/err"; } && ok "older kept copy refused while a later install stands" || bad "older rollback rc=$rc $(cat "$t/err")"
AP_CONTENT_DST=$t/dst5 inst rollback "$tarb"; r1=$?; AP_CONTENT_DST=$t/dst5 inst rollback "$tara"; r2=$?
{ [ "$r1" -eq 0 ] && [ "$r2" -eq 0 ] && [ ! -e "$t/dst5/skills/z" ] && [ ! -e "$t/dst5/AGENTS.md" ] && [ ! -e "$t/dst5/.content-paths" ]; } && ok "rollbacks in reverse order reach the first state" || bad "reverse rollbacks $r1 $r2 $(cat "$t/err")"
# refusals: uncommitted content; a commit that is not on origin/main; a checkout at another commit.
echo dirty >> content/AGENTS.md; inst install "$c7"; rc=$?; git checkout -q -- content
[ "$rc" -eq 2 ] && ok "uncommitted content refused" || bad "uncommitted rc=$rc"
echo three > content/AGENTS.md; sums; git add -A; git commit -q -m three; c3=$(git rev-parse HEAD)
inst install "$c3"; rc=$?; [ "$rc" -eq 2 ] && ok "commit not on origin/main refused" || bad "unmerged rc=$rc"
inst install "$c1"; rc=$?; [ "$rc" -eq 2 ] && ok "checkout at another commit refused" || bad "other commit rc=$rc"
# rollback-check: every check of rollback that does not read the target, writing nothing. A kept copy this script
# wrote passes; each refusal is the line and the exit rollback prints for the same inputs; no file changes.
snap() { (cd "$1" && find . -type f -o -type d | sort | xargs -d '\n' stat -c '%n %s %Y' | sha256sum | cut -c1-16); }
ck=$t/ck; mkdir -p "$ck"; absent=$t/no-such-target
fresh() { rm -f "$ck"/k.tar*; cp "$tar2" "$ck/k.tar"; cp "$tar2.paths" "$ck/k.tar.paths"; (cd "$ck" && sha256sum k.tar > k.tar.sha256); }
rcheck() { # <name> <expected stderr prefix>: rollback-check refuses as rollback does, and changes nothing
  local before after rc1 rc2 e1 e2; before=$(snap "$ck")
  AP_CONTENT_DST=$absent inst rollback-check "$ck/k.tar"; rc1=$?; e1=$(cat "$t/err")
  AP_CONTENT_DST=$t/dstx inst rollback "$ck/k.tar"; rc2=$?; e2=$(cat "$t/err"); after=$(snap "$ck")
  { [ "$rc1" -eq 2 ] && [ "$rc2" -eq 2 ] && [ -n "$e1" ] && [ "$e1" = "$e2" ] && [[ "$e1" == *"refuse: $2"* ]] && [ "$before" = "$after" ] && [ ! -e "$absent" ] && [ ! -e "$t/dstx" ]; } \
    && ok "rollback-check refuses $1 as rollback does, changes nothing" || bad "rollback-check $1 rc=$rc1/$rc2 [$e1] [$e2]"
}
fresh; before=$(snap "$ck"); AP_CONTENT_DST=$absent inst rollback-check "$ck/k.tar"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$before" = "$(snap "$ck")" ] && [ ! -e "$absent" ] && [ ! -s "$t/err" ]; } && ok "rollback-check takes a kept copy this script wrote" || bad "rollback-check of a kept copy rc=$rc $(cat "$t/err")"
fresh; rm "$ck/k.tar.sha256"; rcheck "a missing .sha256" "tarball, .sha256 or .paths missing"
fresh; rm "$ck/k.tar.paths"; rcheck "a missing .paths" "tarball, .sha256 or .paths missing"
fresh; (cd "$ck" && sha256sum k.tar.paths > k.tar.sha256); rcheck "a checksum line that names another file" "the checksum file names another file than the tarball"
fresh; echo x >> "$ck/k.tar"; rcheck "a wrong checksum" "the tarball does not match its checksum"
fresh; mkdir -p "$t/evil" && echo e > "$t/evil/evil.txt" && tar -C "$t/evil" -cf "$ck/k.tar" evil.txt && (cd "$ck" && sha256sum k.tar > k.tar.sha256); rcheck "a member that is not the installer's" "the tarball lists a path that is not the installer's"
fresh; echo '../escape' >> "$ck/k.tar.paths"; rcheck "an entry of .paths that is not owned" "unexpected path in .paths"
fresh; rm "$ck/k.tar"; rcheck "a missing tarball" "tarball, .sha256 or .paths missing"
AP_CONTENT_DST=$absent inst rollback-check; rc=$?; [ "$rc" -eq 2 ] && grep -q '^refuse: usage: rollback-check' "$t/err" && ok "rollback-check wants one tarball" || bad "rollback-check usage rc=$rc"
# symmetric Claude + Antigravity skill symlink management:
# links every installed skill in $DST/skills/* (including third-party skills already in $DST/skills/),
# prunes dangling symlinks (retired skills), preserves non-managed regular dirs (e.g. synced/) and
# valid external symlinks, and stays consistent across retire + rollback.
rm -rf "$t/dst6" "$t/claude-skills" "$t/gemini-skills" "$t/ext-skill"
mkdir -p "$t/dst6/skills/academy-counseling" "$t/claude-skills/synced" "$t/gemini-skills/custom-local" "$t/ext-skill"
echo ac > "$t/dst6/skills/academy-counseling/SKILL.md"
echo local > "$t/claude-skills/synced/keep.txt"
echo local > "$t/gemini-skills/custom-local/SKILL.md"
echo ext > "$t/ext-skill/SKILL.md"
ln -s "$t/dst6/skills/explain-precisely" "$t/gemini-skills/explain-precisely"
ln -s "$t/dst6/skills/herdr-hermes" "$t/gemini-skills/herdr-hermes"
ln -s "$t/dst6/skills/lead-monitor" "$t/gemini-skills/lead-monitor"
ln -s "$t/dst6/skills/explain-precisely" "$t/claude-skills/explain-precisely"
ln -s "$t/ext-skill" "$t/gemini-skills/external-valid"
git checkout -q "$c7"
AP_CONTENT_DST=$t/dst6 AP_CLAUDE_SKILLS_DIR=$t/claude-skills AP_GEMINI_SKILLS_DIR=$t/gemini-skills inst install "$c7"; rc=$?; tar_sym=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] \
  && [ "$(readlink "$t/claude-skills/x")" = "$t/dst6/skills/x" ] \
  && [ "$(readlink "$t/claude-skills/z")" = "$t/dst6/skills/z" ] \
  && [ "$(readlink "$t/claude-skills/academy-counseling")" = "$t/dst6/skills/academy-counseling" ] \
  && [ "$(readlink "$t/gemini-skills/x")" = "$t/dst6/skills/x" ] \
  && [ "$(readlink "$t/gemini-skills/z")" = "$t/dst6/skills/z" ] \
  && [ "$(readlink "$t/gemini-skills/academy-counseling")" = "$t/dst6/skills/academy-counseling" ] \
  && [ ! -L "$t/gemini-skills/explain-precisely" ] \
  && [ ! -L "$t/gemini-skills/herdr-hermes" ] \
  && [ ! -L "$t/gemini-skills/lead-monitor" ] \
  && [ ! -L "$t/claude-skills/explain-precisely" ] \
  && [ -d "$t/claude-skills/synced" ] && [ ! -L "$t/claude-skills/synced" ] && [ "$(cat "$t/claude-skills/synced/keep.txt")" = local ] \
  && [ -d "$t/gemini-skills/custom-local" ] && [ ! -L "$t/gemini-skills/custom-local" ] \
  && [ -L "$t/gemini-skills/external-valid" ] && [ "$(readlink "$t/gemini-skills/external-valid")" = "$t/ext-skill" ]; } \
  && ok "symmetric skill sync links all skills, prunes dangling symlinks, keeps regular dirs" \
  || bad "symmetric skill sync rc=$rc $(cat "$t/err")"
# retiring a skill prunes its symlinks in both CLIs; rollback restores them.
git checkout -q -- content && git checkout -q "$c7"
git rm -q -r content/skills/z; c8=$(commit eight)
AP_CONTENT_DST=$t/dst6 AP_CLAUDE_SKILLS_DIR=$t/claude-skills AP_GEMINI_SKILLS_DIR=$t/gemini-skills inst install "$c8"; rc=$?; tar_ret=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] && [ ! -L "$t/claude-skills/z" ] && [ ! -L "$t/gemini-skills/z" ] \
  && [ -L "$t/claude-skills/x" ] && [ -L "$t/gemini-skills/x" ]; } \
  && ok "retiring skill prunes symlinks symmetrically" || bad "retire symlink prune rc=$rc $(cat "$t/err")"
AP_CONTENT_DST=$t/dst6 AP_CLAUDE_SKILLS_DIR=$t/claude-skills AP_GEMINI_SKILLS_DIR=$t/gemini-skills inst rollback "$tar_ret"; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(readlink "$t/claude-skills/z")" = "$t/dst6/skills/z" ] \
  && [ "$(readlink "$t/gemini-skills/z")" = "$t/dst6/skills/z" ] \
  && [ -d "$t/claude-skills/synced" ]; } \
  && ok "rollback restores retired skill symlinks symmetrically" || bad "rollback symlink restore rc=$rc $(cat "$t/err")"
# rollback-check never touches skill symlink dirs.
AP_CONTENT_DST=$absent AP_CLAUDE_SKILLS_DIR=$t/no-claude-skills AP_GEMINI_SKILLS_DIR=$t/no-gemini-skills AP_AGY_ACCOUNTS_DIR=$t/no-agy-accts inst rollback-check "$tar_sym"; rc=$?
{ [ "$rc" -eq 0 ] && [ ! -e "$t/no-claude-skills" ] && [ ! -e "$t/no-gemini-skills" ] && [ ! -e "$t/no-agy-accts" ]; } \
  && ok "rollback-check does not touch skill symlink dirs" || bad "rollback-check skill dirs rc=$rc"
# multi-account Antigravity skill dir sync: syncs per-account dir, skips already-symlinked account, prunes dangling links.
rm -rf "$t/agy-accts"
mkdir -p "$t/agy-accts/own/.gemini/config/skills" "$t/agy-accts/linked/.gemini/config"
ln -s "$t/dst6/skills/retired-old" "$t/agy-accts/own/.gemini/config/skills/retired-old"
ln -s "$t/gemini-skills" "$t/agy-accts/linked/.gemini/config/skills"
AP_CONTENT_DST=$t/dst6 AP_CLAUDE_SKILLS_DIR=$t/claude-skills AP_GEMINI_SKILLS_DIR=$t/gemini-skills AP_AGY_ACCOUNTS_DIR=$t/agy-accts inst install "$c8"; rc=$?
{ [ "$rc" -eq 0 ] \
  && [ "$(readlink "$t/agy-accts/own/.gemini/config/skills/x")" = "$t/dst6/skills/x" ] \
  && [ ! -L "$t/agy-accts/own/.gemini/config/skills/retired-old" ] \
  && [ -L "$t/agy-accts/linked/.gemini/config/skills" ] \
  && [ "$(readlink "$t/agy-accts/linked/.gemini/config/skills")" = "$t/gemini-skills" ]; } \
  && ok "multi-account AGY skill sync links own dirs and preserves symlinked accounts" \
  || bad "multi-account AGY skill sync rc=$rc $(cat "$t/err")"
[ "$fails" -eq 0 ] && echo "test-install-content: PASS" || { echo "test-install-content: $fails FAILED"; exit 1; }
