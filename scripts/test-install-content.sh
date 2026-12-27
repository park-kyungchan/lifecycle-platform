#!/usr/bin/env bash
# Test of scripts/install-content.sh in temporary directories: install, a second install, rollback,
# a damaged kept copy, a failure in the middle of the swap, and the refusals. Run by ./check (content part).
set -uo pipefail
script=${1:-$(cd "$(dirname "$0")" && pwd -P)/install-content.sh}
t=$(mktemp -d); trap 'rm -rf -- "$t"' EXIT
r=$t/repo; mkdir -p "$r/scripts" "$r/content/runtime-references" "$r/content/skills/x"
cp "$script" "$r/scripts/install-content.sh"
cd "$r" && git init -q . && git config user.email t@example.invalid && git config user.name t
sums() { (cd "$r/content" && find . -type f ! -name SHA256SUMS ! -name README.md | sed 's|^\./||' | LC_ALL=C sort | xargs -d '\n' sha256sum > SHA256SUMS); }
commit() { sums; git add -A; git commit -q -m "$1"; git update-ref refs/remotes/origin/main HEAD; git rev-parse HEAD; }
commit_no_sums() { rm -f "$r/content/SHA256SUMS"; git add -A; git commit -q -m "$1"; git update-ref refs/remotes/origin/main HEAD; git rev-parse HEAD; }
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
fresh() { rm -f "$ck"/k.tar*; cp "$tar2" "$ck/k.tar"; cp "$tar2.paths" "$ck/k.tar.paths"; (cd "$ck" && sha256sum k.tar > k.tar.sha256); if [ -f "$tar2.owned-before" ]; then cp "$tar2.owned-before" "$ck/k.tar.owned-before"; (cd "$ck" && sha256sum k.tar.owned-before > k.tar.owned-before.sha256); fi; if [ -f "$tar2.symlinks" ]; then cp "$tar2.symlinks" "$ck/k.tar.symlinks"; (cd "$ck" && sha256sum k.tar.symlinks > k.tar.symlinks.sha256); fi; }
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

# CLI hook installation, merge preserving herdr entries byte-identical, secret-safe Claude kept copy (0600),
# idempotent second install (`hooks=same`), rollback-check, byte-identical rollback, and drift detection (`check`).
repo_src=$(cd "$(dirname "$script")/.." && pwd -P)
mkdir -p "$r/deploy"
cp -a "$repo_src/deploy/hooks" "$r/deploy/hooks"
c9=$(commit nine)
rm -rf "$t/dst7" "$t/bk7" "$t/hooks-root"
mkdir -p "$t/hooks-root/gemini/config" \
  "$t/hooks-root/agy-accts/acct-a/.gemini/config" \
  "$t/hooks-root/agy-accts/acct-b/.gemini/config" \
  "$t/hooks-root/agy-accts/acct-linked/.gemini/config" \
  "$t/hooks-root/claude-a" "$t/hooks-root/claude-b"

g_hooks="$t/hooks-root/gemini/config/hooks.json"
a_hooks="$t/hooks-root/agy-accts/acct-a/.gemini/config/hooks.json"
b_hooks="$t/hooks-root/agy-accts/acct-b/.gemini/config/hooks.json"
l_hooks="$t/hooks-root/agy-accts/acct-linked/.gemini/config/hooks.json"
c_set_a="$t/hooks-root/claude-a/settings.json"
c_set_b="$t/hooks-root/claude-b/settings.json"
secret_env="SECRET_HOOK_TEST_TOKEN_9f8e7d6c"

cat > "$g_hooks" <<'JSON'
{
  "herdr": {
    "Stop": [
      {
        "type": "command",
        "command": "/usr/local/bin/herdr hook stop"
      }
    ]
  }
}
JSON
cat > "$a_hooks" <<'JSON'
{"herdr":{"Stop":[{"type":"command","command":"/usr/local/bin/herdr-acct-a"}]}}
JSON
# acct-b has no hooks.json yet (created on install, removed on rollback).
# acct-linked symlinks hooks.json to primary g_hooks (must stay a symlink).
ln -s "$g_hooks" "$l_hooks"
cat > "$c_set_a" <<JSON
{
  "env": {
    "TEST_CREDENTIAL": "$secret_env"
  },
  "hooks": {
    "Notification": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/usr/local/bin/herdr hook notification"
          }
        ]
      }
    ],
    "Stop": [
      {
        "hooks": [
          {
            "type": "command",
            "command": "/usr/local/bin/herdr hook stop"
          }
        ]
      }
    ]
  }
}
JSON
# claude-b has env only and NO hooks key yet.
cat > "$c_set_b" <<JSON
{
  "env": {
    "OTHER_SECRET": "$secret_env"
  }
}
JSON
chmod 0600 "$c_set_a" "$c_set_b"

cp -p "$g_hooks" "$t/orig-g.json"
cp -p "$a_hooks" "$t/orig-a.json"
cp -p "$c_set_a" "$t/orig-ca.json"
cp -p "$c_set_b" "$t/orig-cb.json"

hinst() {
  AP_CONTENT_DST=$t/dst7 \
  AP_CONTENT_BACKUP_DIR=$t/bk7 \
  AP_GEMINI_HOOKS_FILE=$g_hooks \
  AP_AGY_ACCOUNTS_DIR=$t/hooks-root/agy-accts \
  AP_CLAUDE_SETTINGS_FILES="$c_set_a:$c_set_b" \
    inst "$@"
}

# 1. First install merges ap request into every target, preserves herdr entries byte-identical,
#    writes 0600 kept copies under 0700 backup dir, and leaks no env secret to output or backup.
hinst install "$c9"; rc=$?
tar_h1=$(sed -n 's/.*backup=//p' "$t/out")
bk_mode=$(stat -c '%a' "$t/bk7")
hk_mode=$(stat -c '%a' "$tar_h1.hooks" 2>/dev/null || echo missing)
hk_sha_mode=$(stat -c '%a' "$tar_h1.hooks.sha256" 2>/dev/null || echo missing)
{ [ "$rc" -eq 0 ] \
  && grep -q 'hooks=written' "$t/out" \
  && [ "$bk_mode" = 700 ] && [ "$hk_mode" = 600 ] && [ "$hk_sha_mode" = 600 ] \
  && grep -q '/usr/local/bin/ap request' "$g_hooks" \
  && grep -q '/usr/local/bin/ap request' "$a_hooks" \
  && grep -q '/usr/local/bin/ap request' "$b_hooks" \
  && [ -L "$l_hooks" ] && [ "$(readlink "$l_hooks")" = "$g_hooks" ] \
  && grep -q '/usr/local/bin/ap request' "$c_set_a" \
  && grep -q '/usr/local/bin/ap request' "$c_set_b" \
  && grep -Fq '"herdr":{"Stop":[{"type":"command","command":"/usr/local/bin/herdr-acct-a"}]}' "$a_hooks" \
  && grep -Fq '/usr/local/bin/herdr hook stop' "$g_hooks" \
  && grep -Fq '/usr/local/bin/herdr hook notification' "$c_set_a" \
  && grep -Fq '/usr/local/bin/herdr hook stop' "$c_set_a" \
  && grep -Fq "$secret_env" "$c_set_a" \
  && grep -Fq "$secret_env" "$c_set_b" \
  && ! grep -Fq "$secret_env" "$t/out" \
  && ! grep -Fq "$secret_env" "$t/err" \
  && ! grep -rFq "$secret_env" "$t/bk7"; } \
  && ok "hooks install merges all targets, preserves herdr entries, keeps 0600 backups without env secrets" \
  || bad "hooks install rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"

# 2. Second install answers hooks=same and leaves all hook files byte-identical.
h_before=$(sha256sum "$g_hooks" "$a_hooks" "$b_hooks" "$c_set_a" "$c_set_b")
hinst install "$c9"; rc=$?
tar_h2=$(sed -n 's/.*backup=//p' "$t/out")
h_after=$(sha256sum "$g_hooks" "$a_hooks" "$b_hooks" "$c_set_a" "$c_set_b")
{ [ "$rc" -eq 0 ] && grep -q 'hooks=same' "$t/out" && [ "$h_before" = "$h_after" ] && ! grep -rFq "$secret_env" "$t/bk7"; } \
  && ok "second hooks install answers hooks=same and writes nothing" \
  || bad "second hooks install rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"

# 3. Read-back check reports same; simulated CLI overwrite drift is reported and restored by next install.
hinst check; rc=$?
{ [ "$rc" -eq 0 ] && [ "$(cat "$t/out")" = same ]; } \
  && ok "install-content.sh check passes when content and hooks match" \
  || bad "check same rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"
printf '{"herdr":{"Stop":[{"type":"command","command":"/usr/local/bin/herdr-acct-a"}]}}\n' > "$a_hooks"
hinst check; rc=$?
{ [ "$rc" -eq 1 ] && grep -Fq "differs $a_hooks hooks_drift" "$t/out" && ! grep -Fq "$secret_env" "$t/out" "$t/err"; } \
  && ok "install-content.sh check detects drifted hook file without leaking secrets" \
  || bad "check drift rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"
hinst install "$c9"; rc=$?
tar_h3=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] && grep -q 'hooks=written' "$t/out" && grep -q '/usr/local/bin/ap request' "$a_hooks"; } \
  && ok "next install restores drifted hook file" \
  || bad "restore drifted hook rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"

# 4. rollback-check accepts valid hooks kept copy and refuses tampered .hooks identically to rollback.
hinst rollback-check "$tar_h1"; rc=$?
{ [ "$rc" -eq 0 ] && [ ! -s "$t/err" ]; } \
  && ok "rollback-check accepts kept copy with hooks sidecar" \
  || bad "rollback-check hooks rc=$rc $(cat "$t/err")"
cp "$tar_h1" "$t/badh.tar"; cp "$tar_h1.paths" "$t/badh.tar.paths"
(cd "$t" && sha256sum badh.tar > badh.tar.sha256)
cp "$tar_h1.hooks" "$t/badh.tar.hooks"
(cd "$t" && sha256sum badh.tar.hooks > badh.tar.hooks.sha256)
echo ' ' >> "$t/badh.tar.hooks"
AP_CONTENT_DST=$absent inst rollback-check "$t/badh.tar"; rc1=$?; e1=$(cat "$t/err")
hinst rollback "$t/badh.tar"; rc2=$?; e2=$(cat "$t/err")
{ [ "$rc1" -eq 2 ] && [ "$rc2" -eq 2 ] && [ "$e1" = "$e2" ] && [[ "$e1" == *"hooks kept copy does not match its checksum"* ]]; } \
  && ok "rollback-check refuses tampered hooks kept copy identically to rollback" \
  || bad "tampered hooks kept copy rc=$rc1/$rc2 [$e1] [$e2]"

# 5. Rollback to tar_h1 restores every hook file byte-identical (herdr entries & env intact, newly created acct-b gone).
hinst rollback "$tar_h1"; rc=$?
{ [ "$rc" -eq 0 ] \
  && cmp -s "$g_hooks" "$t/orig-g.json" \
  && cmp -s "$a_hooks" "$t/orig-a.json" \
  && [ ! -e "$b_hooks" ] \
  && [ -L "$l_hooks" ] && [ "$(readlink "$l_hooks")" = "$g_hooks" ] \
  && cmp -s "$c_set_a" "$t/orig-ca.json" \
  && cmp -s "$c_set_b" "$t/orig-cb.json" \
  && [ "$(stat -c '%a' "$c_set_a")" = 600 ] \
  && [ "$(stat -c '%a' "$c_set_b")" = 600 ]; } \
  && ok "rollback restores all hook files byte-identical including herdr entries and env" \
  || bad "hooks rollback rc=$rc $(cat "$t/err")"

# 6. Empty target set (AP_CONTENT_DST set with no hook target vars) skips hook step without refusing.
rm -rf "$t/dst8"
AP_CONTENT_DST=$t/dst8 AP_CONTENT_BACKUP_DIR=$t/bk7 inst install "$c9"; rc=$?
{ [ "$rc" -eq 0 ] && ! grep -q 'hooks=' "$t/out"; } \
  && ok "empty hook target set skips hook step without refusing" \
  || bad "empty hook targets rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"

# --- Wave 11 Installer, Symlink Snapshot, Event-Scoped Hooks & Path B Rollback Fixtures ---

# W11-1: Codex default/custom-dst isolation, .system/ preserved, external dangling link preserved, owned dangling link pruned.
rm -rf "$t/dstw" "$t/bkw" "$t/codex-skills" "$t/gemini-skills-w" "$t/claude-skills-w" "$t/ext-target-w"
mkdir -p "$t/codex-skills/.system/sys-a" "$t/ext-target-w"
echo sys > "$t/codex-skills/.system/sys-a/SKILL.md"
ln -s "$t/tmp-nonexistent-external-skill" "$t/codex-skills/ext-dangling"
ln -s "$t/dstw/skills/retired-managed" "$t/codex-skills/retired-managed"
ln -s "$t/ext-target-w" "$t/codex-skills/x"
AP_CONTENT_DST=$t/dstw AP_CONTENT_BACKUP_DIR=$t/bkw \
  AP_CLAUDE_SKILLS_DIR=$t/claude-skills-w AP_GEMINI_SKILLS_DIR=$t/gemini-skills-w AP_CODEX_SKILLS_DIR=$t/codex-skills \
  inst install "$c9"; rc=$?
tar_w1=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc" -eq 0 ] \
  && [ -f "$t/codex-skills/.system/sys-a/SKILL.md" ] \
  && [ -L "$t/codex-skills/ext-dangling" ] \
  && [ "$(readlink "$t/codex-skills/ext-dangling")" = "$t/tmp-nonexistent-external-skill" ] \
  && [ ! -L "$t/codex-skills/retired-managed" ] \
  && [ "$(readlink "$t/codex-skills/x")" = "$t/dstw/skills/x" ] \
  && [ -f "$tar_w1.symlinks" ] && [ -f "$tar_w1.symlinks.sha256" ] \
  && [ "$(stat -c '%a' "$tar_w1.symlinks")" = 600 ]; } \
  && ok "W11 codex sync preserves .system and external dangling, prunes owned dangling, writes 0600 .symlinks" \
  || bad "W11 codex sync rc=$rc out=$(cat "$t/out") err=$(cat "$t/err")"

# W11-2: Host rollback restores pre-existing external symlink verbatim without calling sync_skill_links() and verifies snapshot.
AP_CONTENT_DST=$t/dstw AP_CONTENT_BACKUP_DIR=$t/bkw \
  AP_CLAUDE_SKILLS_DIR=$t/claude-skills-w AP_GEMINI_SKILLS_DIR=$t/gemini-skills-w AP_CODEX_SKILLS_DIR=$t/codex-skills \
  inst rollback "$tar_w1"; rc=$?
{ [ "$rc" -eq 0 ] \
  && [ -L "$t/codex-skills/x" ] && [ "$(readlink "$t/codex-skills/x")" = "$t/ext-target-w" ] \
  && [ -L "$t/codex-skills/retired-managed" ] \
  && [ -L "$t/codex-skills/ext-dangling" ] \
  && [ -f "$tar_w1" ] && [ -f "$tar_w1.symlinks" ] && [ -f "$tar_w1.symlinks.sha256" ]; } \
  && ok "W11 host rollback restores exact external symlinks and keeps recovery copies" \
  || bad "W11 host rollback rc=$rc $(cat "$t/err")"

# W11-3: Non-symlink collision refused fail-closed on install preflight AND detected on check.
rm -rf "$t/dstcol" "$t/bkcol" "$t/col-codex"
mkdir -p "$t/col-codex/x"
echo collide > "$t/col-codex/x/SKILL.md"
AP_CONTENT_DST=$t/dstcol AP_CONTENT_BACKUP_DIR=$t/bkcol AP_CODEX_SKILLS_DIR=$t/col-codex \
  inst install "$c9"; rc=$?
{ [ "$rc" -eq 2 ] && grep -q 'skill_collision@' "$t/err" && [ ! -e "$t/dstcol/AGENTS.md" ]; } \
  && ok "W11 regular dir collision refused in preflight with zero partial mutations" \
  || bad "W11 collision preflight rc=$rc $(cat "$t/err")"
AP_CONTENT_DST=$t/dstw AP_CONTENT_BACKUP_DIR=$t/bkw AP_CODEX_SKILLS_DIR=$t/col-codex \
  inst install "$c9"; rc=$?
mkdir -p "$t/dstcol-ck"; AP_CONTENT_DST=$t/dstcol-ck AP_CONTENT_BACKUP_DIR=$t/bkcol inst install "$c9"
AP_CONTENT_DST=$t/dstcol-ck AP_CONTENT_BACKUP_DIR=$t/bkcol AP_CODEX_SKILLS_DIR=$t/col-codex \
  inst check; rc=$?
{ [ "$rc" -eq 1 ] && grep -q 'collision_not_symlink' "$t/out"; } \
  && ok "W11 check detects non-symlink collision consistently" \
  || bad "W11 check collision rc=$rc out=$(cat "$t/out")"

# W11-4: Versioned backup contract requires .symlinks for Wave 11 tarballs (contract >= 2)
#        and .hooks for .backup-requires-hooks, while allowing pre-Wave-11 legacy tarballs without markers.
cp "$tar_w1" "$t/nosym.tar"; cp "$tar_w1.sha256" "$t/nosym.tar.sha256"; cp "$tar_w1.paths" "$t/nosym.tar.paths"
sed -i "s|$(basename "$tar_w1")|nosym.tar|" "$t/nosym.tar.sha256"
AP_CONTENT_DST=$absent inst rollback-check "$t/nosym.tar"; rc=$?
{ [ "$rc" -eq 2 ] && grep -q 'symlinks snapshot' "$t/err"; } \
  && ok "W11 versioned backup refuses missing .symlinks" \
  || bad "W11 missing .symlinks rc=$rc $(cat "$t/err")"

# Legacy tarball lacking .backup-contract-version still passes rollback-check without .symlinks.
mkdir -p "$t/legacy-stage"
echo leg > "$t/legacy-stage/AGENTS.md"
tar -C "$t/legacy-stage" -cf "$t/legacy.tar" AGENTS.md
printf 'AGENTS.md\n' > "$t/legacy.tar.paths"
(cd "$t" && sha256sum legacy.tar > legacy.tar.sha256)
AP_CONTENT_DST=$absent inst rollback-check "$t/legacy.tar"; rc=$?
[ "$rc" -eq 0 ] \
  && ok "W11 legacy pre-Wave-11 tarball passes rollback-check without .symlinks" \
  || bad "W11 legacy tarball rc=$rc $(cat "$t/err")"

# Tarball with .backup-requires-hooks refuses missing .hooks/.hooks.sha256.
rm -rf "$t/dsthr" "$t/bkhr" "$t/hroot-hr"
mkdir -p "$t/hroot-hr/claude"
printf '{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"herdr stop"}]}]}}\n' > "$t/hroot-hr/claude/settings.json"
AP_CONTENT_DST=$t/dsthr AP_CONTENT_BACKUP_DIR=$t/bkhr \
  AP_CLAUDE_SETTINGS_FILES="$t/hroot-hr/claude/settings.json" \
  inst install "$c9"; rc=$?
tar_hr=$(sed -n 's/.*backup=//p' "$t/out")
cp "$tar_hr" "$t/nohk.tar"; cp "$tar_hr.paths" "$t/nohk.tar.paths"; cp "$tar_hr.symlinks" "$t/nohk.tar.symlinks"
(cd "$t" && sha256sum nohk.tar > nohk.tar.sha256 && sha256sum nohk.tar.symlinks > nohk.tar.symlinks.sha256)
AP_CONTENT_DST=$absent inst rollback-check "$t/nohk.tar"; rc=$?
{ [ "$rc" -eq 2 ] && grep -q 'hooks kept copy' "$t/err"; } \
  && ok "W11 backup with .backup-requires-hooks refuses missing .hooks" \
  || bad "W11 missing .hooks rc=$rc $(cat "$t/err")"

# W11-5: Transactional failure recovery AFTER partial symlink sync restores content, hooks, manifest, and symlinks.
rm -rf "$t/dstfail" "$t/bkfail" "$t/csk-fail" "$t/hfail"
mkdir -p "$t/csk-fail" "$t/hfail"
ln -s "$t/ext-target-w" "$t/csk-fail/x"
printf '{"env":{"K":"V"},"hooks":{"SessionStart":[{"matcher":"compact","hooks":[{"type":"command","command":"bash /root/.claude/hooks/herdr-agent-state.sh session"}]}]}}\n' > "$t/hfail/settings.json"
cp -p "$t/hfail/settings.json" "$t/hfail-orig.json"
AP_CONTENT_DST=$t/dstfail AP_CONTENT_BACKUP_DIR=$t/bkfail AP_CODEX_SKILLS_DIR=$t/csk-fail AP_CLAUDE_SETTINGS_FILES="$t/hfail/settings.json" \
  inst install "$c9"; rc=$?
echo changed > content/AGENTS.md; c_fail=$(commit fail-mid-sync)
printf '#!/bin/sh\nfor a in "$@"; do case "$a" in */dstfail/skills/x) exit 1;; esac; done\nexec /bin/ln "$@"\n' > "$t/fakebin/ln"
# Force symlink swap failure by wrapping readlink? Even simpler: point x to something else so ln -sfn is invoked.
ln -sfn "$t/ext-target-w" "$t/csk-fail/x"
PATH="$t/fakebin:$PATH" chmod +x "$t/fakebin/ln"
PATH="$t/fakebin:$PATH" AP_CONTENT_DST=$t/dstfail AP_CONTENT_BACKUP_DIR=$t/bkfail AP_CODEX_SKILLS_DIR=$t/csk-fail AP_CLAUDE_SETTINGS_FILES="$t/hfail/settings.json" \
  inst install "$c_fail"; rc=$?
{ [ "$rc" -eq 1 ] && grep -q '^install_failed_restored@' "$t/err" \
  && [ -L "$t/csk-fail/x" ] && [ "$(readlink "$t/csk-fail/x")" = "$t/ext-target-w" ] \
  && ! ls -d "$t/dstfail"/.old-* > /dev/null 2>&1; } \
  && ok "W11 failure after swap/during symlink sync restores previous state cleanly" \
  || bad "W11 mid-sync failure rc=$rc err=$(cat "$t/err") x=$(readlink "$t/csk-fail/x" 2>/dev/null)"

# W11-6: Event-scoped SessionStart merge replaces the retired fk-compact-hook.sh and earlier managed
#        ap status --brief forms with the timeout-bounded failure-notice hook, preserves herdr and foreign
#        hooks, keeps exact AP_REQ_RE delimiters, does NOT capture 'agent-platform request', deduplicates
#        managed entries, and actively removes obsolete events.
mkdir -p "$t/fake-ap-dir"
cat > "$t/fake-ap-dir/ap" <<'SH'
#!/bin/sh
case "${FAKE_AP_MODE:-fail}" in
  ok)
    printf 'first rules:\n00.01 r1: keep\n'
    exit 0
    ;;
  not_found)
    printf '{"error":{"code":"store_not_found","field":"store","detail":"store does not exist"}}\n' >&2
    exit 2
    ;;
  hang)
    sleep 20
    exit 0
    ;;
  *)
    printf '{"error":{"code":"store_answer_unreadable","field":"fn","detail":"The store does not answer, so holds are unknown. Do reversible work in Git only, keep the owner'\''s words in the task directory, and do not merge, deliver or delete."}}\n' >&2
    exit 2
    ;;
esac
SH
chmod +x "$t/fake-ap-dir/ap"
ss_notice='The first rules and holds could not be read: do reversible work in Git only; do not merge, deliver or delete.'
ss_cmd=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["SessionStart"][0]["hooks"][0]["command"])' "$repo_src/deploy/hooks/claude.json")
ss_timeout=$(python3 -c 'import json,sys; d=json.load(open(sys.argv[1])); print(d["SessionStart"][0]["hooks"][0]["timeout"])' "$repo_src/deploy/hooks/claude.json")
ss_cmd_test="${ss_cmd//\/usr\/local\/bin\/ap/$t/fake-ap-dir/ap}"
FAKE_AP_MODE=fail sh -c "$ss_cmd_test" > "$t/ss-fail-out" 2> "$t/ss-fail-err"; rc_ss_fail=$?
FAKE_AP_MODE=not_found sh -c "$ss_cmd_test" > "$t/ss-nf-out" 2> "$t/ss-nf-err"; rc_ss_nf=$?
FAKE_AP_MODE=ok sh -c "$ss_cmd_test" > "$t/ss-ok-out" 2> "$t/ss-ok-err"; rc_ss_ok=$?
FAKE_AP_MODE=hang timeout 14 sh -c "$ss_cmd_test" > "$t/ss-hang-out" 2> "$t/ss-hang-err"; rc_ss_hang=$?
{ [ "$ss_timeout" -eq 15 ] \
  && [ "$rc_ss_fail" -eq 0 ] \
  && grep -Fq 'store_answer_unreadable' "$t/ss-fail-out" \
  && grep -Fq "$ss_notice" "$t/ss-fail-out" \
  && [ ! -s "$t/ss-fail-err" ] \
  && [ "$rc_ss_nf" -eq 0 ] \
  && grep -Fq 'store_not_found' "$t/ss-nf-out" \
  && grep -Fq "$ss_notice" "$t/ss-nf-out" \
  && [ ! -s "$t/ss-nf-err" ] \
  && [ "$rc_ss_ok" -eq 0 ] \
  && grep -Fq '00.01 r1: keep' "$t/ss-ok-out" \
  && ! grep -Fq "$ss_notice" "$t/ss-ok-out" \
  && [ ! -s "$t/ss-ok-err" ] \
  && [ "$rc_ss_hang" -eq 0 ] \
  && grep -Fq "$ss_notice" "$t/ss-hang-out" \
  && [ ! -s "$t/ss-hang-err" ]; } \
  && ok "SessionStart hook command bounds hangs below hook timeout, prints failure notice, and passes normal brief" \
  || bad "SessionStart hook command rc_fail=$rc_ss_fail rc_nf=$rc_ss_nf rc_ok=$rc_ss_ok rc_hang=$rc_ss_hang hang_out=$(cat "$t/ss-hang-out") fail_out=$(cat "$t/ss-fail-out")"

rm -rf "$t/dstss" "$t/bkss" "$t/hss"
mkdir -p "$t/hss"
cat > "$t/hss/settings.json" <<'JSON'
{
  "env": {"KEEP": "yes"},
  "hooks": {
    "SessionStart": [
      {
        "matcher": "^(startup|resume|clear|compact|fork)$",
        "hooks": [
          {"type": "command", "command": "bash '/root/.claude/hooks/herdr-agent-state.sh' session", "timeout": 10},
          {"type": "command", "command": "/another/location/fk-compact-hook.sh"},
          {"type": "command", "command": "echo fk-compact-hook.sh"},
          {"type": "command", "command": "/another/location/ap status --brief"},
          {"type": "command", "command": "/another/location/ap status --brief 2>&1 || true"},
          {"type": "command", "command": "timeout -k 2 10 /another/location/ap status --brief 2>&1 || echo 'The first rules and holds could not be read: do reversible work in Git only; do not merge, deliver or delete.'"},
          {"type": "command", "command": "/usr/local/bin/ap status --brief custom-intent"},
          {"type": "command", "command": "/usr/local/bin/ap status --brief custom-intent 2>&1 || true"},
          {"type": "command", "command": "timeout -k 2 10 /usr/local/bin/ap status --brief custom-intent 2>&1 || echo 'The first rules and holds could not be read: do reversible work in Git only; do not merge, deliver or delete.'"},
          {"type": "command", "command": "timeout -k 2 10 /usr/local/bin/ap status --brief 2>&1 || echo 'custom notice'"},
          {"type": "command", "command": "/usr/local/bin/ap status --brief"},
          {"type": "command", "command": "/usr/local/bin/ap status --brief 2>&1 || true"},
          {"type": "command", "command": "/root/.agents/skills/forest-keeper/scripts/fk-compact-hook.sh"},
          {"type": "command", "command": "bash '/root/.agents/skills/forest-keeper/scripts/fk-compact-hook.sh'"}
        ]
      }
    ],
    "UserPromptSubmit": [
      {"hooks": [{"type": "command", "command": "true && /usr/local/bin/ap request; echo done"}]},
      {"hooks": [{"type": "command", "command": "agent-platform request --custom"}]}
    ]
  }
}
JSON
cp -p "$t/hss/settings.json" "$t/hss-orig.json"
AP_CONTENT_DST=$t/dstss AP_CONTENT_BACKUP_DIR=$t/bkss AP_CLAUDE_SETTINGS_FILES="$t/hss/settings.json" \
  inst install "$c_fail"; rc=$?
tar_ss=$(sed -n 's/.*backup=//p' "$t/out")
ss_verify=$(python3 -c '
import json, sys
h = json.load(open(sys.argv[1]))["hooks"]
ss = h["SessionStart"]
cmds = [x["command"] for g in ss for x in g["hooks"]]
notice = "The first rules and holds could not be read: do reversible work in Git only; do not merge, deliver or delete."
old_canon = "/root/.agents/skills/forest-keeper/scripts/fk-compact-hook.sh"
old_bare = "/usr/local/bin/ap status --brief"
old_redirect = "/usr/local/bin/ap status --brief 2>&1 || true"
new_canon = f"timeout -k 2 10 /usr/local/bin/ap status --brief 2>&1 || echo \x27{notice}\x27"
assert "bash \x27/root/.claude/hooks/herdr-agent-state.sh\x27 session" in cmds, cmds
assert "/another/location/fk-compact-hook.sh" in cmds, cmds
assert "echo fk-compact-hook.sh" in cmds, cmds
assert "/another/location/ap status --brief" in cmds, cmds
assert "/another/location/ap status --brief 2>&1 || true" in cmds, cmds
assert f"timeout -k 2 10 /another/location/ap status --brief 2>&1 || echo \x27{notice}\x27" in cmds, cmds
assert "/usr/local/bin/ap status --brief custom-intent" in cmds, cmds
assert "/usr/local/bin/ap status --brief custom-intent 2>&1 || true" in cmds, cmds
assert f"timeout -k 2 10 /usr/local/bin/ap status --brief custom-intent 2>&1 || echo \x27{notice}\x27" in cmds, cmds
assert "timeout -k 2 10 /usr/local/bin/ap status --brief 2>&1 || echo \x27custom notice\x27" in cmds, cmds
assert old_canon not in cmds, cmds
assert old_bare not in cmds, cmds
assert old_redirect not in cmds, cmds
assert not any("bash \x27" + old_canon in c for c in cmds), cmds
assert cmds.count(new_canon) == 1, cmds
managed = [g for g in ss if any(x["command"] == new_canon for x in g["hooks"])]
assert len(managed) == 1 and managed[0].get("matcher") == "^(startup|resume|clear|compact)$", managed
ups_cmds = [x["command"] for g in h["UserPromptSubmit"] for x in g["hooks"]]
# Exact AP_REQ_RE must preserve unmanaged "agent-platform request --custom" and replace chained ap request.
assert "agent-platform request --custom" in ups_cmds, ups_cmds
assert "/usr/local/bin/ap request || exit 1" in ups_cmds, ups_cmds
print("OK")
' "$t/hss/settings.json" 2>&1)
{ [ "$rc" -eq 0 ] && [ "$ss_verify" = "OK" ]; } \
  && ok "W11 event-scoped merge replaces old hooks with timeout-bounded brief hook and preserves foreign hooks" \
  || bad "W11 event-scoped merge rc=$rc verify=$ss_verify err=$(cat "$t/err")"

# Idempotent second install reports hooks=same.
AP_CONTENT_DST=$t/dstss AP_CONTENT_BACKUP_DIR=$t/bkss AP_CLAUDE_SETTINGS_FILES="$t/hss/settings.json" \
  inst install "$c_fail"; rc=$?
{ [ "$rc" -eq 0 ] && grep -q 'hooks=same' "$t/out"; } \
  && ok "W11 second SessionStart install is idempotent (hooks=same)" \
  || bad "W11 idempotent SessionStart rc=$rc out=$(cat "$t/out")"

# W11-7: Obsolete managed event removal: remove SessionStart from deploy/hooks/claude.json -> active removal keeps herdr & foreign.
python3 -c 'import json,sys; p=sys.argv[1]; d=json.load(open(p)); d.pop("SessionStart",None); json.dump(d,open(p,"w"),indent=2)' "$r/deploy/hooks/claude.json"
c_obs=$(commit obsolete-sessionstart)
AP_CONTENT_DST=$t/dstss AP_CONTENT_BACKUP_DIR=$t/bkss AP_CLAUDE_SETTINGS_FILES="$t/hss/settings.json" \
  inst install "$c_obs"; rc=$?
obs_ok=$(python3 -c '
import json, sys
h = json.load(open(sys.argv[1]))["hooks"]
cmds = [x["command"] for g in h["SessionStart"] for x in g["hooks"]]
notice = "The first rules and holds could not be read: do reversible work in Git only; do not merge, deliver or delete."
new_canon = f"timeout -k 2 10 /usr/local/bin/ap status --brief 2>&1 || echo \x27{notice}\x27"
assert new_canon not in cmds, cmds
assert "bash \x27/root/.claude/hooks/herdr-agent-state.sh\x27 session" in cmds, cmds
assert "/another/location/fk-compact-hook.sh" in cmds, cmds
assert "/another/location/ap status --brief" in cmds, cmds
assert "/another/location/ap status --brief 2>&1 || true" in cmds, cmds
assert f"timeout -k 2 10 /another/location/ap status --brief 2>&1 || echo \x27{notice}\x27" in cmds, cmds
assert "/usr/local/bin/ap status --brief custom-intent" in cmds, cmds
assert "/usr/local/bin/ap status --brief custom-intent 2>&1 || true" in cmds, cmds
assert f"timeout -k 2 10 /usr/local/bin/ap status --brief custom-intent 2>&1 || echo \x27{notice}\x27" in cmds, cmds
assert "timeout -k 2 10 /usr/local/bin/ap status --brief 2>&1 || echo \x27custom notice\x27" in cmds, cmds
print("OK")
' "$t/hss/settings.json" 2>&1)
AP_CONTENT_DST=$t/dstss AP_CONTENT_BACKUP_DIR=$t/bkss AP_CLAUDE_SETTINGS_FILES="$t/hss/settings.json" inst check; rc_ck=$?
{ [ "$rc" -eq 0 ] && [ "$obs_ok" = "OK" ] && [ "$rc_ck" -eq 0 ]; } \
  && ok "W11 obsolete SessionStart managed hook actively removed and check passes" \
  || bad "W11 obsolete removal rc=$rc ck=$rc_ck ok=$obs_ok err=$(cat "$t/err")"

# Rollback restores pre-Wave-11 settings.json byte-identically.
# First roll back c_obs (latest), then roll back tar_ss!
git checkout -q "$c_fail"
AP_CONTENT_DST=$t/dstss AP_CONTENT_BACKUP_DIR=$t/bkss AP_CLAUDE_SETTINGS_FILES="$t/hss/settings.json" \
  inst rollback "$tar_ss"; rc=$?
{ [ "$rc" -eq 0 ] && cmp -s "$t/hss/settings.json" "$t/hss-orig.json"; } \
  && ok "W11 rollback restores settings.json byte-identically" \
  || bad "W11 settings byte-identical rollback rc=$rc $(cat "$t/err")"

# W11-8: Path B exact full Git-revert rollback fixture (NO preceding host rollback!):
#   Wave 11 install over external symlinks + external dangling symlinks + SessionStart hook
#   -> ACTUAL reverted origin/main legacy installer (when git history present) over Claude/Gemini/AGY paths
#      (leaves Wave 11 SessionStart hook behind, deletes external dangling symlink, leaves Codex drift)
#   -> post-revert replay of .hooks + .symlinks using saved Wave 11 helper
#   -> final verify-symlinks and byte-identical settings.json verification pass verbatim!
rm -rf "$t/dstpb" "$t/bkpb" "$t/csk-pb" "$t/gsk-pb" "$t/clk-pb" "$t/hpb" "$t/ext-pb"
mkdir -p "$t/csk-pb" "$t/gsk-pb" "$t/clk-pb" "$t/hpb" "$t/ext-pb"
ln -s "$t/ext-pb" "$t/csk-pb/x"
ln -s "$t/ext-pb" "$t/gsk-pb/x"
ln -s "$t/ext-pb" "$t/clk-pb/x"
ln -s "$t/nonexistent-user-dangling-pb" "$t/csk-pb/user-dangling"
ln -s "$t/nonexistent-user-dangling-pb" "$t/gsk-pb/user-dangling"
ln -s "$t/nonexistent-user-dangling-pb" "$t/clk-pb/user-dangling"
printf '{"hooks":{"SessionStart":[{"matcher":"compact","hooks":[{"type":"command","command":"bash /root/.claude/hooks/herdr-agent-state.sh session"}]}]}}\n' > "$t/hpb/settings.json"
cp -p "$t/hpb/settings.json" "$t/hpb-orig.json"
cp "$r/scripts/install-content.sh" "$t/w11-helper.sh"
AP_CONTENT_DST=$t/dstpb AP_CONTENT_BACKUP_DIR=$t/bkpb \
  AP_CLAUDE_SKILLS_DIR=$t/clk-pb AP_GEMINI_SKILLS_DIR=$t/gsk-pb AP_CODEX_SKILLS_DIR=$t/csk-pb \
  AP_CLAUDE_SETTINGS_FILES="$t/hpb/settings.json" \
  inst install "$c_fail"; rc=$?
tar_pb=$(sed -n 's/.*backup=//p' "$t/out")
# Execute pinned pre-Wave-11 installer (f01af09e) when available in repo_src (never moving origin/main).
if git -C "$repo_src" cat-file -e f01af09e:scripts/install-content.sh 2>/dev/null; then
  git -C "$repo_src" show f01af09e:scripts/install-content.sh > "$r/scripts/install-content.sh"
  chmod +x "$r/scripts/install-content.sh"
  git -C "$repo_src" show f01af09e:deploy/hooks/claude.json > "$r/deploy/hooks/claude.json"
  c_rev=$(commit reverted-legacy)
  AP_CONTENT_DST=$t/dstpb AP_CONTENT_BACKUP_DIR=$t/bkpb \
    AP_CLAUDE_SKILLS_DIR=$t/clk-pb AP_GEMINI_SKILLS_DIR=$t/gsk-pb AP_CODEX_SKILLS_DIR=$t/csk-pb \
    AP_CLAUDE_SETTINGS_FILES="$t/hpb/settings.json" \
    inst install "$c_rev"; rc_leg=$?
  # Restore Wave 11 script in test repo after legacy step.
  cp "$t/w11-helper.sh" "$r/scripts/install-content.sh"
  cp -a "$repo_src/deploy/hooks" "$r/deploy/"
  [ "$rc_leg" -eq 0 ] || bad "W11 Path B legacy install rc=$rc_leg $(cat "$t/err")"
  # Confirm legacy installer actually deleted external dangling symlink on Claude/Gemini AND left SessionStart hook!
  [ ! -L "$t/clk-pb/user-dangling" ] && [ ! -L "$t/gsk-pb/user-dangling" ] || bad "W11 Path B legacy installer did not delete dangling link"
  grep -Fq "$ss_cmd" "$t/hpb/settings.json" || bad "W11 Path B legacy installer unexpectedly removed SessionStart hook"
else
  ln -sfn "$t/dstpb/skills/x" "$t/csk-pb/x"
  rm -f "$t/csk-pb/user-dangling" "$t/gsk-pb/user-dangling" "$t/clk-pb/user-dangling"
fi
# Step 3: Post-revert replay using saved Wave 11 helper (hooks restore + symlinks restore).
bash "$t/w11-helper.sh" restore-hooks "$tar_pb.hooks"; rc_rh=$?
bash "$t/w11-helper.sh" restore-symlinks "$tar_pb.symlinks"; rc_rs=$?
# Verify final host symlinks verbatim and settings.json byte-identically against snapshot!
bash "$t/w11-helper.sh" verify-symlinks "$tar_pb.symlinks"; rc_vs=$?
{ [ "$rc" -eq 0 ] && [ "$rc_rh" -eq 0 ] && [ "$rc_rs" -eq 0 ] && [ "$rc_vs" -eq 0 ] \
  && cmp -s "$t/hpb/settings.json" "$t/hpb-orig.json" \
  && [ -L "$t/csk-pb/x" ] && [ "$(readlink "$t/csk-pb/x")" = "$t/ext-pb" ] \
  && [ -L "$t/gsk-pb/user-dangling" ] && [ "$(readlink "$t/gsk-pb/user-dangling")" = "$t/nonexistent-user-dangling-pb" ] \
  && [ -L "$t/clk-pb/user-dangling" ] && [ "$(readlink "$t/clk-pb/user-dangling")" = "$t/nonexistent-user-dangling-pb" ] \
  && [ -L "$t/csk-pb/user-dangling" ] && [ "$(readlink "$t/csk-pb/user-dangling")" = "$t/nonexistent-user-dangling-pb" ]; } \
  && ok "W11 Path B post-revert replay restores hooks, external & dangling symlinks verbatim" \
  || bad "W11 Path B rc=$rc rh=$rc_rh rs=$rc_rs vs=$rc_vs"

# W11-8b: Non-symlink collision during rollback restore refused fail-closed without partial mutation.
rm -rf "$t/csk-pb/x" && mkdir -p "$t/csk-pb/x"
bash "$r/scripts/install-content.sh" restore-symlinks "$tar_pb.symlinks" > "$t/out" 2> "$t/err"; rc_col=$?
{ [ "$rc_col" -eq 2 ] && grep -q 'skill_collision@' "$t/err"; } \
  && ok "W11 rollback restore refuses non-symlink collision fail-closed" \
  || bad "W11 rollback restore collision rc=$rc_col $(cat "$t/err")"

git diff --quiet && c_hk=$(git rev-parse HEAD) || c_hk=$(commit restore-after-path-b)

# W11-10: backup / --backup-only creates full fsynced rollback bundle (.tar, .sha256, .paths, .owned-before, .hooks, .symlinks),
# passes rollback-check, prints backup= and sha256=, and leaves target untouched.
rm -rf "$t/dstbk" "$t/bkbk" "$t/csk-bk" "$t/hbk"
mkdir -p "$t/csk-bk" "$t/hbk"
printf '{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"herdr stop"}]}]}}\n' > "$t/hbk/settings.json"
cp -p "$t/hbk/settings.json" "$t/hbk-orig.json"
AP_CONTENT_DST=$t/dstbk AP_CONTENT_BACKUP_DIR=$t/bkbk \
  AP_CODEX_SKILLS_DIR=$t/csk-bk AP_CLAUDE_SETTINGS_FILES="$t/hbk/settings.json" \
  inst install "$c_hk"; rc=$?
cp -p "$t/hbk/settings.json" "$t/hbk-orig.json"
dstbk_before=$(tree "$t/dstbk")
echo "new-after-backup" > content/AGENTS.md; c_bk=$(commit bk-target)
AP_CONTENT_DST=$t/dstbk AP_CONTENT_BACKUP_DIR=$t/bkbk \
  AP_CODEX_SKILLS_DIR=$t/csk-bk AP_CLAUDE_SETTINGS_FILES="$t/hbk/settings.json" \
  inst backup "$c_bk"; rc_bk=$?
tar_bk=$(sed -n 's/^backup=//p' "$t/out")
sha_bk=$(sed -n 's/^sha256=//p' "$t/out")
actual_sha_bk=$(sha256sum "$tar_bk" 2>/dev/null | awk '{print $1}')
AP_CONTENT_DST=$absent inst rollback-check "$tar_bk"; rc_rbc=$?
{ [ "$rc" -eq 0 ] && [ "$rc_bk" -eq 0 ] && [ "$rc_rbc" -eq 0 ] \
  && [ -n "$tar_bk" ] && [ -f "$tar_bk" ] && [ -f "$tar_bk.sha256" ] \
  && [ -f "$tar_bk.paths" ] && [ -f "$tar_bk.owned-before" ] && [ -f "$tar_bk.owned-before.sha256" ] \
  && [ -f "$tar_bk.hooks" ] && [ -f "$tar_bk.hooks.sha256" ] \
  && [ -f "$tar_bk.symlinks" ] && [ -f "$tar_bk.symlinks.sha256" ] \
  && tar -tf "$tar_bk" | grep -qxF '.backup-requires-owned-before' \
  && [ "$(stat -c '%a' "$t/bkbk")" = 700 ] \
  && [ "$(stat -c '%a' "$tar_bk")" = 600 ] \
  && [ "$(stat -c '%a' "$tar_bk.sha256")" = 600 ] \
  && [ "$(stat -c '%a' "$tar_bk.owned-before")" = 600 ] \
  && [ "$(stat -c '%a' "$tar_bk.owned-before.sha256")" = 600 ] \
  && [ "$sha_bk" = "$actual_sha_bk" ] \
  && [ "$(tree "$t/dstbk")" = "$dstbk_before" ] \
  && cmp -s "$t/hbk/settings.json" "$t/hbk-orig.json"; } \
  && ok "backup mode creates full fsynced 0600 bundle passing rollback-check with zero target mutation" \
  || bad "backup mode rc=$rc/$rc_bk/$rc_rbc sha=$sha_bk/$actual_sha_bk err=$(cat "$t/err")"

# W11-11: rollback-check fails closed when .backup-requires-owned-before is set and .owned-before or .owned-before.sha256 is missing or tampered.
cp -p "$tar_bk.owned-before" "$t/ob-saved"
cp -p "$tar_bk.owned-before.sha256" "$t/ob-sha-saved"
rm -f "$tar_bk.owned-before"
AP_CONTENT_DST=$absent inst rollback-check "$tar_bk"; rc_ob_miss=$?
cp -p "$t/ob-saved" "$tar_bk.owned-before"
rm -f "$tar_bk.owned-before.sha256"
AP_CONTENT_DST=$absent inst rollback-check "$tar_bk"; rc_ob_sh_miss=$?
cp -p "$t/ob-sha-saved" "$tar_bk.owned-before.sha256"
echo "tampered" >> "$tar_bk.owned-before"
AP_CONTENT_DST=$absent inst rollback-check "$tar_bk"; rc_ob_bad=$?
cp -p "$t/ob-saved" "$tar_bk.owned-before"
AP_CONTENT_DST=$absent inst rollback-check "$tar_bk"; rc_ob_ok=$?
{ [ "$rc_ob_miss" -ne 0 ] && [ "$rc_ob_sh_miss" -ne 0 ] && [ "$rc_ob_bad" -ne 0 ] && [ "$rc_ob_ok" -eq 0 ]; } \
  && ok "rollback-check enforces .owned-before existence and SHA-256" \
  || bad "owned-before rollback-check rc=$rc_ob_miss/$rc_ob_sh_miss/$rc_ob_bad/$rc_ob_ok err=$(cat "$t/err")"

# Commits without content/SHA256SUMS: install, check, drift, missing file, dirty checkout,
# path with a space, and rollback in both directions (with-sums <-> without-sums).
rm -rf "$t/dstns" "$t/bkns"
echo "repo readme" > "$r/content/README.md"
echo "space v1" > "$r/content/runtime-references/note with space.md"
c_with=$(commit with-sums-space)
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst install "$c_with"; rc_w=$?
echo "agents no-sums" > "$r/content/AGENTS.md"
echo "space v2" > "$r/content/runtime-references/note with space.md"
c_nosums=$(commit_no_sums without-sums-space)
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst install "$c_nosums"; rc_ns=$?
tar_ns=$(sed -n 's/.*backup=//p' "$t/out")
{ [ "$rc_w" -eq 0 ] && [ "$rc_ns" -eq 0 ] \
  && [ "$(cat "$t/dstns/AGENTS.md")" = "agents no-sums" ] \
  && [ "$(cat "$t/dstns/runtime-references/note with space.md")" = "space v2" ] \
  && [ ! -e "$t/dstns/README.md" ] && [ ! -e "$t/dstns/SHA256SUMS" ]; } \
  && ok "install without SHA256SUMS handles space paths and excludes README.md" \
  || bad "install without SHA256SUMS rc=$rc_w/$rc_ns err=$(cat "$t/err")"

# Check passes against Git tree even when the working checkout is dirty.
echo "dirty checkout" > "$r/content/AGENTS.md"
echo "untracked" > "$r/content/runtime-references/untracked.md"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst check; rc_dirty_ck=$?
git checkout -q -- content && rm -f "$r/content/runtime-references/untracked.md"
{ [ "$rc_dirty_ck" -eq 0 ] && [ "$(cat "$t/out")" = same ]; } \
  && ok "check without SHA256SUMS reads Git tree and ignores dirty checkout" \
  || bad "check dirty checkout rc=$rc_dirty_ck out=$(cat "$t/out") err=$(cat "$t/err")"

# Changed installed file and missing installed file are both detected as content_drift.
echo "drifted" > "$t/dstns/runtime-references/note with space.md"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst check; rc_drift=$?
rm -f "$t/dstns/runtime-references/note with space.md"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst check; rc_miss=$?
{ [ "$rc_drift" -eq 1 ] && [ "$rc_miss" -eq 1 ] && grep -q 'content_drift' "$t/out"; } \
  && ok "check without SHA256SUMS detects drifted and missing installed files" \
  || bad "check drift/missing rc=$rc_drift/$rc_miss out=$(cat "$t/out")"

# Restore c_nosums, then roll back from commit without SHA256SUMS to commit with SHA256SUMS.
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst rollback "$tar_ns"; rc_rb1=$?
git checkout -q "$c_with"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst check; rc_ck1=$?
{ [ "$rc_rb1" -eq 0 ] && [ "$rc_ck1" -eq 0 ] \
  && [ "$(cat "$t/dstns/runtime-references/note with space.md")" = "space v1" ]; } \
  && ok "rollback from commit without SHA256SUMS to commit with SHA256SUMS passes check" \
  || bad "rollback no-sums->with-sums rc=$rc_rb1/$rc_ck1 out=$(cat "$t/out") err=$(cat "$t/err")"

# Reverse direction: install commit with SHA256SUMS over commit without SHA256SUMS, then roll back.
git checkout -q "$c_nosums"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst install "$c_nosums"; rc_re=$?
echo "agents with-sums again" > "$r/content/AGENTS.md"
echo "space v3" > "$r/content/runtime-references/note with space.md"
c_with2=$(commit with-sums-again)
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst install "$c_with2"; rc_w2=$?
tar_w2=$(sed -n 's/.*backup=//p' "$t/out")
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst rollback "$tar_w2"; rc_rb2=$?
git checkout -q "$c_nosums"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst check; rc_ck2=$?
{ [ "$rc_re" -eq 0 ] && [ "$rc_w2" -eq 0 ] && [ "$rc_rb2" -eq 0 ] && [ "$rc_ck2" -eq 0 ] \
  && [ "$(cat "$t/dstns/AGENTS.md")" = "agents no-sums" ] \
  && [ "$(cat "$t/dstns/runtime-references/note with space.md")" = "space v2" ]; } \
  && ok "rollback from commit with SHA256SUMS to commit without SHA256SUMS passes check" \
  || bad "rollback with-sums->no-sums rc=$rc_re/$rc_w2/$rc_rb2/$rc_ck2 out=$(cat "$t/out") err=$(cat "$t/err")"

# STANDING-RULES.md at the root of content/ is installed, checked, and rolled back cleanly.
echo "standing rules v1" > "$r/content/STANDING-RULES.md"
c_rules=$(commit_no_sums standing-rules)
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst install "$c_rules"; rc_sr1=$?
tar_sr=$(sed -n 's/.*backup=//p' "$t/out")
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst check; rc_srck=$?
{ [ "$rc_sr1" -eq 0 ] && [ "$rc_srck" -eq 0 ] \
  && [ "$(cat "$t/dstns/STANDING-RULES.md")" = "standing rules v1" ]; } \
  && ok "STANDING-RULES.md installs and passes check" \
  || bad "STANDING-RULES.md install rc=$rc_sr1/$rc_srck out=$(cat "$t/out") err=$(cat "$t/err")"
AP_CONTENT_DST=$t/dstns AP_CONTENT_BACKUP_DIR=$t/bkns inst rollback "$tar_sr"; rc_srrb=$?
git checkout -q "$c_nosums"
{ [ "$rc_srrb" -eq 0 ] && [ ! -e "$t/dstns/STANDING-RULES.md" ]; } \
  && ok "rollback removes added STANDING-RULES.md" \
  || bad "STANDING-RULES.md rollback rc=$rc_srrb out=$(cat "$t/out") err=$(cat "$t/err")"

# Long tar listing (>256 KB) must not lose a match to SIGPIPE/pipefail when grep -q exits early:
# (a) foreign paths as the FIRST members (>256 KB), with SIGPIPE ignored (as on GitHub);
# (b) .backup-requires-owned-before as the FIRST member with no .owned-before sidecar.
big=$t/big-stage; mkdir -p "$big/skills/x"
: > "$big/.backup-requires-owned-before"
python3 -I -B - "$big/skills/x" <<'PY'
import os, sys
base = sys.argv[1]
prefix = "a" * 190
for i in range(1500):
    open(os.path.join(base, f"{prefix}_{i:04d}"), "wb").close()
PY
tar -C "$big" -cf "$t/long-owned.tar" .backup-requires-owned-before skills/x
(cd "$t" && sha256sum long-owned.tar > long-owned.tar.sha256)
printf 'skills/x\n' > "$t/long-owned.tar.paths"
AP_CONTENT_DST=$absent inst rollback-check "$t/long-owned.tar"
rc_lo=$?; err_lo=$(cat "$t/err")
{ [ "$rc_lo" -eq 2 ] && grep -q '^refuse: owned-before backup or \.owned-before\.sha256 missing$' "$t/err"; } \
  && ok "long tar listing with .backup-requires-owned-before first member refused when .owned-before missing" \
  || bad "long tar owned-before first member rc=$rc_lo err=$(printf '%s' "$err_lo" | tr '\n' ' ')"
mv "$big/skills/x" "$big/foreign"
tar -C "$big" -cf "$t/long-foreign.tar" foreign
(cd "$t" && sha256sum long-foreign.tar > long-foreign.tar.sha256)
printf 'skills/x\n' > "$t/long-foreign.tar.paths"
(trap '' PIPE; AP_CONTENT_DST=$absent inst rollback-check "$t/long-foreign.tar")
rc_lf=$?; err_lf=$(cat "$t/err")
{ [ "$rc_lf" -eq 2 ] && grep -q '^refuse: the tarball lists a path that is not the installer'\''s$' "$t/err"; } \
  && ok "long tar listing with foreign first member refused with SIGPIPE ignored" \
  || bad "long tar foreign first member rc=$rc_lf err=$(printf '%s' "$err_lf" | tr '\n' ' ')"

[ "$fails" -eq 0 ] && echo "test-install-content: PASS" || { echo "test-install-content: $fails FAILED"; exit 1; }
