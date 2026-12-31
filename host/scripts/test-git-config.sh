#!/usr/bin/env bash
# Tests of git/: the includeIf matching and the roster checks (git/hooks/pre-commit
# and git/hooks/pre-push). Everything runs in scratch
# directories from mktemp -d, with a synthetic roster (made-up names and ids) and
# Git's own configuration matching; no network, no root, no host path.
set -euo pipefail

# The directory host/ of the repository: git/ and scripts/ lie in it.
repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd -P)

# Nothing of the caller's Git environment reaches the scratch repositories.
while IFS= read -r name; do
  unset "$name"
done < <(env | sed -n 's/^\(GIT_[A-Za-z0-9_]*\)=.*/\1/p')

scratch=$(mktemp -d)
scratch=$(cd -P "$scratch" && pwd)
trap 'rm -rf -- "$scratch"' EXIT

failures=0
checks=0

# pass_if <description> <command...>: the command must succeed.
pass_if() {
  local description=$1
  shift
  checks=$((checks + 1))
  if ! "$@"; then
    printf 'test-git-config: FAIL %s\n' "$description" >&2
    failures=$((failures + 1))
  fi
}
not() { ! "$@"; }
equals() { [[ "$1" == "$2" ]]; }

# --- the scratch configuration -------------------------------------------------
mkdir -p "$scratch/lib/hooks" "$scratch/roster" "$scratch/work" "$scratch/platforms" \
  "$scratch/root-workspace/work" "$scratch/root-workspace/platforms" \
  "$scratch/root-workspace/external/reference-docs" \
  "$scratch/other" "$scratch/elsewhere" "$scratch/home" "$scratch/xdg"

rewrite() {
  sed -e "s|/usr/local/lib/agents-git|$scratch/lib|g" \
      -e "s|/home/palantirkc/work/|$scratch/work/|g" \
      -e "s|/home/palantirkc/platforms/|$scratch/platforms/|g" \
      -e "s|/root/workspace/work/|$scratch/root-workspace/work/|g" \
      -e "s|/root/workspace/archive/|$scratch/root-workspace/archive/|g" \
      -e "s|/root/workspace/platforms/|$scratch/root-workspace/platforms/|g" \
      -e "s|/root/workspace/external/reference-docs/|$scratch/root-workspace/external/reference-docs/|g" \
      -e "s|/var/lib/agent-platform/private/pupil-terms/roster\*\.json|$scratch/roster/students-*.json|g" \
      "$1" >"$2"
}
for file in clones lessons system; do
  rewrite "$repo_root/git/$file.gitconfig" "$scratch/lib/$file.gitconfig"
done
for hook in pre-commit pre-push; do
  cp "$repo_root/git/hooks/$hook" "$scratch/lib/hooks/$hook"
  chmod 0755 "$scratch/lib/hooks/$hook"
done
cp "$repo_root/git/hooks/private_forms.py" "$scratch/lib/hooks/"

cat >"$scratch/global.gitconfig" <<CFG
[user]
	name = Test Agent
	email = test-agent@example.invalid
[init]
	defaultBranch = main
[protocol "file"]
	allow = always
[include]
	path = $scratch/lib/system.gitconfig
CFG
export GIT_CONFIG_NOSYSTEM=1
export GIT_CONFIG_GLOBAL="$scratch/global.gitconfig"
# Keep rustup's toolchain home across the HOME override so the rustfmt proxy works.
rustup_home=${RUSTUP_HOME:-${HOME:+$HOME/.rustup}}
if [[ -n "$rustup_home" && -d "$rustup_home" ]]; then
  export RUSTUP_HOME="$rustup_home"
fi
export HOME="$scratch/home"
export XDG_CONFIG_HOME="$scratch/xdg"
export GIT_TERMINAL_PROMPT=0

# The synthetic roster: made-up names and ids, one non-ASCII, one numeric.
cat >"$scratch/roster/students-a.json" <<'JSON'
[
  {"student_name": "Zelda Quillfeather", "student_id": "QX7741", "grade": 3},
  {"student_name": "Ünal Bergström", "student_id": 90817},
  {"student_name": "Marta Vessel", "student_id": "MV-3302", "note": "not a term"}
]
JSON
printf '%s\n' 'Zelda Quillfeather' 'QX7741' 'Ünal Bergström' '90817' 'Marta Vessel' 'MV-3302' \
  >"$scratch/leakterms"

# --- helpers ------------------------------------------------------------------
rc=0
runner=(git)
# commit_try <repo> [git options...]: commits the staged changes; the output is
# in $scratch/out and the exit status in $rc.
commit_try() {
  local repo=$1
  shift
  rc=0
  "${runner[@]}" -C "$repo" "$@" commit -q -m probe >"$scratch/out" 2>&1 || rc=$?
}
leak_free() { ! grep -aqF -f "$scratch/leakterms" "$scratch/out"; }
out_lines() { grep -c '' "$scratch/out" || true; }
out_has() { grep -aqE -- "$1" "$scratch/out"; }

make_repo() {
  mkdir -p "$1"
  git init -q -b main "$1"
  git -C "$1" commit -q --allow-empty -m seed
}
case_number=0
new_ws() {
  case_number=$((case_number + 1))
  ws="$scratch/work/ws-case$case_number"
  make_repo "$ws"
}
stage() { # repo file content
  printf '%s\n' "$3" >"$1/$2"
  git -C "$1" add -- "$2"
}
refused_with() { # description, expected line pattern, expected number of lines
  pass_if "$1: exit status" equals "$rc" 1
  pass_if "$1: output" out_has "$2"
  pass_if "$1: line count" equals "$(out_lines)" "$3"
  pass_if "$1: no term in the output" leak_free
}

# --- 1. matching: Git's own includeIf ------------------------------------------
new_ws
pass_if "ws repository: hooksPath" equals "$(git -C "$ws" config --get core.hooksPath)" "$scratch/lib/hooks"
pass_if "ws repository: no push.default" equals "$(git -C "$ws" config --get push.default || true)" ""
pass_if "ws repository: scope is the system file's include" \
  equals "$(git -C "$ws" config --show-origin --get core.hooksPath | cut -f1)" "file:$scratch/lib/clones.gitconfig"
stage "$ws" note.txt 'a line with Zelda Quillfeather in it'
commit_try "$ws"
refused_with "ws repository holds a term" '^private_term_staged@note.txt: 1 added lines' 1

for task_dir in ap-demo ont-demo mem-demo; do
  make_repo "$scratch/work/$task_dir"
  pass_if "$task_dir: hooksPath" equals "$(git -C "$scratch/work/$task_dir" config --get core.hooksPath)" "$scratch/lib/hooks"
done

clone="$scratch/platforms/lifecycle-platform"
make_repo "$clone"
pass_if "clone main checkout: hooksPath" equals "$(git -C "$clone" config --get core.hooksPath)" "$scratch/lib/hooks"
pass_if "clone main checkout: roster" \
  equals "$(git -C "$clone" config --get agents.roster)" "$scratch/roster/students-*.json"
pass_if "clone main checkout: no push.default" equals "$(git -C "$clone" config --get push.default || true)" ""
stage "$clone" note.txt 'QX7741'
commit_try "$clone"
refused_with "clone main checkout holds a term" '^private_term_staged@note.txt: 1 added lines' 1
git -C "$clone" reset -q
rm -f "$clone/note.txt"

git -C "$clone" worktree add -q -b linked "$scratch/elsewhere/linked-worktree"
linked="$scratch/elsewhere/linked-worktree"
pass_if "linked worktree: hooksPath" equals "$(git -C "$linked" config --get core.hooksPath)" "$scratch/lib/hooks"
pass_if "linked worktree: no push.default" equals "$(git -C "$linked" config --get push.default || true)" ""
stage "$linked" note.txt 'Marta Vessel'
commit_try "$linked"
refused_with "linked worktree holds a term" '^private_term_staged@note.txt: 1 added lines' 1

# lifecycle-platform, whose engine/ and host/ the check covers: a commit under host/ of a linked worktree.
git -C "$clone" worktree add -q -b unit "$scratch/elsewhere/platform-worktree"
mkdir -p "$scratch/elsewhere/platform-worktree/host"
stage "$scratch/elsewhere/platform-worktree" host/note.txt 'Zelda Quillfeather'
commit_try "$scratch/elsewhere/platform-worktree"
refused_with "lifecycle-platform worktree holds a term under host/" '^private_term_staged@host/note.txt: 1 added lines' 1

for matched_clone in "$scratch/platforms/lifecycle-platform-other" \
    "$scratch/platforms/academy-platform" \
    "$scratch/root-workspace/platforms/academy-platform" \
    "$scratch/root-workspace/platforms/other-clone"; do
  make_repo "$matched_clone"
  pass_if "matched clone $matched_clone: hooksPath" equals "$(git -C "$matched_clone" config --get core.hooksPath)" "$scratch/lib/hooks"
  pass_if "matched clone $matched_clone: roster" \
    equals "$(git -C "$matched_clone" config --get agents.roster)" "$scratch/roster/students-*.json"
  pass_if "matched clone $matched_clone: no push.default" equals "$(git -C "$matched_clone" config --get push.default || true)" ""
  stage "$matched_clone" note.txt 'Zelda Quillfeather'
  commit_try "$matched_clone"
  refused_with "matched clone $matched_clone holds a term" '^private_term_staged@note.txt: 1 added lines' 1
  git -C "$matched_clone" reset -q
  rm -f "$matched_clone/note.txt"
done

for unmatched in "$scratch/other/plain" "$scratch/root-workspace/external/reference-docs" \
    "$scratch/root-workspace/archive-old/demo"; do
  make_repo "$unmatched"
  pass_if "unmatched $(basename "$unmatched"): no hooksPath" equals "$(git -C "$unmatched" config --get core.hooksPath || true)" ""
  pass_if "unmatched $(basename "$unmatched"): no roster" equals "$(git -C "$unmatched" config --get agents.roster || true)" ""
  pass_if "unmatched $(basename "$unmatched"): no push.default" equals "$(git -C "$unmatched" config --get push.default || true)" ""
  stage "$unmatched" note.txt 'Zelda Quillfeather'
  commit_try "$unmatched"
  pass_if "unmatched $(basename "$unmatched"): the commit passes" equals "$rc" 0
done

# No name takes a repository of work/ or of the archive out of the check: homes of programs, their trials, finished
# works, and names that no list ever knew.
for any_name in "$scratch/work/other-demo" "$scratch/root-workspace/work/academy/try/exam/repo" \
    "$scratch/root-workspace/work/learning/program" "$scratch/root-workspace/work/edu-lessons-2" \
    "$scratch/root-workspace/archive/edu-finished/repo" "$scratch/root-workspace/archive/ws-finished"; do
  make_repo "$any_name"
  pass_if "any name $any_name: scope is clones.gitconfig" \
    equals "$(git -C "$any_name" config --show-origin --get core.hooksPath | cut -f1)" "file:$scratch/lib/clones.gitconfig"
  stage "$any_name" note.txt 'Zelda Quillfeather'
  commit_try "$any_name"
  refused_with "any name $any_name holds a term" '^private_term_staged@note.txt: 1 added lines' 1
done

# The lessons' own repository holds the pupils' rows: it commits, and its own hooks run.
lessons="$scratch/root-workspace/work/edu-lessons"
make_repo "$lessons"
pass_if "edu-lessons: hooksPath" equals "$(git -C "$lessons" config --get core.hooksPath)" .git/hooks
printf '#!/bin/sh\ntouch "%s"\n' "$scratch/own-hook-ran" >"$lessons/.git/hooks/pre-commit"
chmod 0755 "$lessons/.git/hooks/pre-commit"
mkdir "$lessons/day"
stage "$lessons" day/note.txt 'Zelda Quillfeather'
commit_try "$lessons/day"
pass_if "edu-lessons: a commit with a term passes" equals "$rc" 0
pass_if "edu-lessons: its own hook ran" test -e "$scratch/own-hook-ran"

# The dual /root/workspace/ prefix matches the same work and clone scopes.
for task_dir in ws-v4 ap-v4 ont-v4 mem-v4; do
  make_repo "$scratch/root-workspace/work/$task_dir"
  pass_if "root-workspace $task_dir: hooksPath" \
    equals "$(git -C "$scratch/root-workspace/work/$task_dir" config --get core.hooksPath)" "$scratch/lib/hooks"
done
rw_clone="$scratch/root-workspace/platforms/lifecycle-platform"
make_repo "$rw_clone"
pass_if "root-workspace clone: hooksPath" equals "$(git -C "$rw_clone" config --get core.hooksPath)" "$scratch/lib/hooks"
pass_if "root-workspace clone: no push.default" equals "$(git -C "$rw_clone" config --get push.default || true)" ""
stage "$rw_clone" note.txt 'QX7741'
commit_try "$rw_clone"
refused_with "root-workspace clone holds a term" '^private_term_staged@note.txt: 1 added lines' 1
git -C "$rw_clone" reset -q
rm -f "$rw_clone/note.txt"

# The system file names the parent clone directories, and the lines carry no ".git".
system_file="$repo_root/git/system.gitconfig"
pass_if "system file: the scopes, in this order" \
  equals "$(sed -n 's/^\[includeIf "gitdir:\(.*\)"\]$/\1/p' "$system_file" | paste -sd ' ')" \
  "/home/palantirkc/work/ /home/palantirkc/platforms/ /root/workspace/work/ /root/workspace/archive/ /root/workspace/platforms/ /root/workspace/work/edu-lessons/"
pass_if "hook pre-commit is executable" test -x "$repo_root/git/hooks/pre-commit"
pass_if "hook pre-push is executable" test -x "$repo_root/git/hooks/pre-push"
pass_if "clones file has no push.default" \
  equals "$(git config --file "$repo_root/git/clones.gitconfig" --get push.default || true)" ""
pass_if "clones file sets roster*.json" \
  equals "$(git config --file "$repo_root/git/clones.gitconfig" --get agents.roster)" \
  "/var/lib/agent-platform/private/pupil-terms/roster*.json"

# --- 2. the check: refusals ----------------------------------------------------
new_ws
stage "$ws" clean.txt 'nothing private here'
commit_try "$ws"
pass_if "a clean commit passes" equals "$rc" 0

new_ws
stage "$ws" clean.txt 'a line with Zelda Quillfeather in it'
commit_try "$ws"
refused_with "a term in an added line" '^private_term_staged@clean.txt: 1 added lines hold a roster name or id$' 1

new_ws
stage "$ws" clean.txt $'Marta Vessel\nplain\nMV-3302 and QX7741'
commit_try "$ws"
refused_with "three added lines hold terms" '^private_term_staged@clean.txt: 2 added lines' 1

new_ws
stage "$ws" clean.txt 'the id is 90817'
commit_try "$ws"
refused_with "a numeric id in an added line" '^private_term_staged@clean.txt: 1 added lines' 1

new_ws
stage "$ws" clean.txt 'Ünal Bergström was here'
commit_try "$ws"
refused_with "a non-ASCII name in an added line" '^private_term_staged@clean.txt: 1 added lines' 1

new_ws
stage "$ws" 'Zelda Quillfeather.txt' 'clean content'
commit_try "$ws"
refused_with "a term in a file name, clean content" \
  '^private_term_staged: 1 staged paths hold a roster name or id$' 1
pass_if "a term in a file name: no path in the output" not out_has 'txt'

new_ws
stage "$ws" 'QX7741.txt' 'Zelda Quillfeather in the content too'
commit_try "$ws"
refused_with "a term in a file name, matching content" \
  '^private_term_staged: 1 staged paths hold a roster name or id$' 1
pass_if "a term in a file name, matching content: no path" not out_has 'txt'

new_ws
stage "$ws" 'Ünal Bergström.txt' 'clean content'
stage "$ws" 'second.txt' 'Marta Vessel'
commit_try "$ws"
refused_with "a non-ASCII name in a file name beside a hit" '^private_term_staged' 2
pass_if "a term-named path and a clean-named hit" out_has '^private_term_staged@second.txt: 1 added lines'
pass_if "a non-ASCII term in a file name: no path of it" not out_has 'Bergstr'

new_ws
stage "$ws" 'données-é.txt' 'Zelda Quillfeather'
commit_try "$ws"
refused_with "a file with a non-ASCII name" '^private_term_staged@données-é.txt: 1 added lines' 1

new_ws
printf '%s\n' one two three four five six seven eight nine ten >"$ws/old.txt"
git -C "$ws" add old.txt
commit_try "$ws"
pass_if "rename: the seed commit passes" equals "$rc" 0
git -C "$ws" mv old.txt new.txt
printf '%s\n' 'Marta Vessel' >>"$ws/new.txt"
git -C "$ws" add new.txt
commit_try "$ws"
refused_with "a rename that adds a term" '^private_term_staged@new.txt: 1 added lines' 1

new_ws
printf '%s\n' '*.dat -diff' '*.tcx diff=tcx' >"$ws/.gitattributes"
git -C "$ws" add .gitattributes
commit_try "$ws"
pass_if "-diff: the attributes commit passes" equals "$rc" 0
stage "$ws" 'x.dat' 'Zelda Quillfeather'
commit_try "$ws"
refused_with "a -diff file" '^private_term_staged@x.dat: 1 added lines' 1

new_ws
printf '%s\n' '*.tcx diff=tcx' >"$ws/.gitattributes"
git -C "$ws" add .gitattributes
commit_try "$ws"
git -C "$ws" config diff.tcx.textconv 'echo hidden #'
stage "$ws" 'x.tcx' 'Zelda Quillfeather'
commit_try "$ws"
refused_with "a textconv driver" '^private_term_staged@x.tcx: 1 added lines' 1

new_ws
git -C "$ws" config diff.external true
stage "$ws" 'x.txt' 'Zelda Quillfeather'
commit_try "$ws"
refused_with "an external diff driver" '^private_term_staged@x.txt: 1 added lines' 1

new_ws
stage "$ws" 'x.txt' 'Zelda Quillfeather'
commit_try "$ws" -c color.diff=always -c color.ui=always
refused_with "color.diff=always" '^private_term_staged@x.txt: 1 added lines' 1

new_ws
printf 'abc\0Zelda Quillfeather\ndef\n' >"$ws/blob.bin"
git -C "$ws" add blob.bin
commit_try "$ws"
refused_with "a file holding a NUL byte" '^private_term_staged@blob.bin: 1 added lines' 1

new_ws
ln -s target "$ws/link"
git -C "$ws" add link
commit_try "$ws"
pass_if "symlink: the seed commit passes" equals "$rc" 0
rm "$ws/link"
printf '%s\n' 'Zelda Quillfeather' >"$ws/link"
git -C "$ws" add link
commit_try "$ws"
refused_with "a symbolic link changed into a file" '^private_term_staged@link: 1 added lines' 1

new_ws
stage "$ws" 'x.txt' '++ Zelda Quillfeather'
commit_try "$ws"
refused_with "an added line beginning ++" '^private_term_staged@x.txt: 1 added lines' 1

new_ws
stage "$ws" 'x.txt' '++ b/harmless'
commit_try "$ws"
pass_if "an added line that looks like a header, clean" equals "$rc" 0

new_ws
stage "$ws" 'x.txt' 'Zelda Quillfeather'
runner=(env SHELLOPTS=xtrace git)
commit_try "$ws"
runner=(git)
pass_if "xtrace inherited: refused" equals "$rc" 1
pass_if "xtrace inherited: no term in the output" leak_free

new_ws
stage "$ws" 'x.txt' 'Zelda Quillfeather'
git -C "$ws" commit -q -m probe --no-verify >/dev/null 2>&1 || true
pass_if "(control) --no-verify skips the check, as the README says" \
  equals "$(git -C "$ws" rev-list --count HEAD)" 2

# --- 3. the check: the roster cannot be read -----------------------------------
roster_case() { # name, glob (or the word ABSENT), then a staged term or clean text
  local name=$1 glob=$2 content=$3
  if [[ "$glob" == ABSENT ]]; then
    case_number=$((case_number + 1))
    ws="$scratch/other/absent-$case_number"
    make_repo "$ws"
    git -C "$ws" config core.hooksPath "$scratch/lib/hooks"
    stage "$ws" x.txt "$content"
    commit_try "$ws"
  else
    new_ws
    stage "$ws" x.txt "$content"
    commit_try "$ws" -c "agents.roster=$glob"
  fi
  refused_with "roster $name" '^roster_unreadable' 1
  pass_if "roster $name: no path in the output" not grep -aqF "$scratch" "$scratch/out"
}
roster_case "key absent" ABSENT 'clean'
roster_case "key absent, term staged" ABSENT 'Zelda Quillfeather'
roster_case "empty value" '' 'clean'

mkdir "$scratch/r-none" "$scratch/r-mixed" "$scratch/r-numeric" "$scratch/r-notjson" "$scratch/r-empty" \
  "$scratch/r-emptyplus" "$scratch/r-renamed" "$scratch/r-nokeys" "$scratch/r-notobj" "$scratch/r-top" \
  "$scratch/r-dir" "$scratch/r-link" "$scratch/r-short" "$scratch/r-nonjsonplus"
roster_case "glob names nothing" "$scratch/r-none/*.json" 'clean'
roster_case "glob names nothing, term staged" "$scratch/nowhere/*.json" 'Zelda Quillfeather'

cp "$scratch/roster/students-a.json" "$scratch/r-mixed/students-a.json"
printf '%s\n' '[{"name": "Aa Bb", "id": "123456"}]' >"$scratch/r-mixed/students-b.json"
roster_case "renamed keys in the second of two files" "$scratch/r-mixed/students-*.json" 'clean'
roster_case "renamed keys in the second of two files, term staged" "$scratch/r-mixed/students-*.json" 'Zelda Quillfeather'

printf '%s\n' '[{"student_id": 7}]' >"$scratch/r-numeric/students-a.json"
roster_case "a one-digit numeric id alone" "$scratch/r-numeric/students-*.json" 'clean'
printf '%s\n' '[{"student_name": "A", "student_id": "7"}]' >"$scratch/r-short/students-a.json"
roster_case "values shorter than 2 characters" "$scratch/r-short/students-*.json" 'clean'

printf '%s\n' 'this is not json {' >"$scratch/r-notjson/students-a.json"
roster_case "a file that is not JSON" "$scratch/r-notjson/students-*.json" 'clean'
cp "$scratch/roster/students-a.json" "$scratch/r-nonjsonplus/students-a.json"
printf '%s\n' 'not json' >"$scratch/r-nonjsonplus/students-b.json"
roster_case "a file that is not JSON beside a good one" "$scratch/r-nonjsonplus/students-*.json" 'clean'

printf '%s\n' '[]' >"$scratch/r-empty/students-a.json"
roster_case "[] alone" "$scratch/r-empty/students-*.json" 'clean'
printf '%s\n' '[{"name": "Aa Bb", "id": "123456"}]' >"$scratch/r-renamed/students-a.json"
roster_case "keys renamed" "$scratch/r-renamed/students-*.json" 'clean'
printf '%s\n' '[{}]' >"$scratch/r-nokeys/students-a.json"
roster_case "keys absent" "$scratch/r-nokeys/students-*.json" 'clean'
printf '%s\n' '["Zelda Quillfeather"]' >"$scratch/r-notobj/students-a.json"
roster_case "an element that is no object" "$scratch/r-notobj/students-*.json" 'clean'
printf '%s\n' '{"student_name": "Zelda Quillfeather"}' >"$scratch/r-top/students-a.json"
roster_case "a top-level object" "$scratch/r-top/students-*.json" 'clean'
mkdir "$scratch/r-dir/students-a.json"
roster_case "a directory named like a roster file" "$scratch/r-dir/students-*.json" 'clean'
ln -s "$scratch/r-link/gone" "$scratch/r-link/students-a.json"
roster_case "a dangling link named like a roster file" "$scratch/r-link/students-*.json" 'clean'

if [[ "$(id -u)" -ne 0 ]]; then
  mkdir "$scratch/r-perm"
  cp "$scratch/roster/students-a.json" "$scratch/r-perm/students-a.json"
  chmod 000 "$scratch/r-perm/students-a.json"
  roster_case "an unreadable file" "$scratch/r-perm/students-*.json" 'clean'
fi

# An empty array beside a good file passes, and the good file's terms still count.
cp "$scratch/roster/students-a.json" "$scratch/r-emptyplus/students-a.json"
printf '%s\n' '[]' >"$scratch/r-emptyplus/students-b.json"
new_ws
stage "$ws" x.txt 'clean'
commit_try "$ws" -c "agents.roster=$scratch/r-emptyplus/students-*.json"
pass_if "[] beside a good file passes a clean commit" equals "$rc" 0
new_ws
stage "$ws" x.txt 'MV-3302'
commit_try "$ws" -c "agents.roster=$scratch/r-emptyplus/students-*.json"
refused_with "[] beside a good file still refuses a term" '^private_term_staged@x.txt: 1 added lines' 1

# The roster errors with xtrace inherited.
new_ws
stage "$ws" x.txt 'clean'
runner=(env SHELLOPTS=xtrace git)
commit_try "$ws" -c "agents.roster=$scratch/r-notjson/students-*.json"
runner=(git)
pass_if "xtrace inherited, roster not JSON: refused" equals "$rc" 1
pass_if "xtrace inherited, roster not JSON: no term, no path" not grep -aqF "$scratch/r-notjson" "$scratch/out"

# --- 5. pre-push ---------------------------------------------------------------
push_try() { # repo [extra git args...]
  local repo=$1
  shift
  rc=0
  "${runner[@]}" -C "$repo" "$@" push >"$scratch/out" 2>&1 || rc=$?
}
new_push_pair() { # creates bare remote and work repo inside ws-* tracking origin/main
  case_number=$((case_number + 1))
  push_remote="$scratch/other/push-remote-$case_number.git"
  ws="$scratch/work/ws-push-$case_number"
  git init -q --bare -b main "$push_remote"
  make_repo "$ws"
  git -C "$ws" remote add origin "$push_remote"
  git -C "$ws" push -q -u origin main
}

# 5a. Clean push passes.
new_push_pair
stage "$ws" clean.txt 'nothing private here'
commit_try "$ws"
pass_if "pre-push clean: commit passes" equals "$rc" 0
push_try "$ws"
pass_if "pre-push clean: push passes" equals "$rc" 0

# 5b. A name brought by a merge from a branch made with --no-verify is refused.
new_push_pair
git -C "$ws" checkout -q -b bad-branch
stage "$ws" secret.txt 'Zelda Quillfeather'
git -C "$ws" commit -q --no-verify -m bypass
git -C "$ws" checkout -q main
git -C "$ws" merge -q --no-ff bad-branch -m merge-bad
push_try "$ws"
pass_if "pre-push merge --no-verify: exit status" equals "$rc" 1
pass_if "pre-push merge --no-verify: output" out_has '^private_term_pushed@secret.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push merge --no-verify: no term in output" leak_free

# 5c. Evil merge adding a line that no parent has (even if removed by a later commit) is refused.
new_push_pair
stage "$ws" shared.txt $'line1\nline2'
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" checkout -q -b side
printf '%s\n' line1 line2 from-side >"$ws/shared.txt"
git -C "$ws" add shared.txt
commit_try "$ws"
git -C "$ws" checkout -q main
printf '%s\n' from-main line1 line2 >"$ws/shared.txt"
git -C "$ws" add shared.txt
commit_try "$ws"
git -C "$ws" merge -q --no-commit --no-ff side >/dev/null 2>&1 || true
printf '%s\n' from-main line1 line2 from-side 'QX7741' >"$ws/shared.txt"
git -C "$ws" add shared.txt
git -C "$ws" commit -q --no-verify -m evil-merge
printf '%s\n' from-main line1 line2 from-side >"$ws/shared.txt"
git -C "$ws" add shared.txt
commit_try "$ws"
push_try "$ws"
pass_if "pre-push evil merge then remove: exit status" equals "$rc" 1
pass_if "pre-push evil merge then remove: output" out_has '^private_term_pushed@shared.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push evil merge then remove: no term in output" leak_free

# 5d. A name brought by cherry-pick is refused.
new_push_pair
git -C "$ws" checkout -q -b cp-src
stage "$ws" note.txt 'Marta Vessel'
git -C "$ws" commit -q --no-verify -m src
cp_sha=$(git -C "$ws" rev-parse HEAD)
git -C "$ws" checkout -q main
git -C "$ws" cherry-pick "$cp_sha" >/dev/null 2>&1 || true
push_try "$ws"
pass_if "pre-push cherry-pick: exit status" equals "$rc" 1
pass_if "pre-push cherry-pick: output" out_has '^private_term_pushed@note.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push cherry-pick: no term in output" leak_free

# 5e. A name in a path is refused (counted, not printed).
new_push_pair
stage "$ws" 'Zelda Quillfeather.txt' 'clean content'
git -C "$ws" commit -q --no-verify -m bad-path
push_try "$ws"
pass_if "pre-push term in path: exit status" equals "$rc" 1
pass_if "pre-push term in path: output" out_has '^private_term_pushed: 1 pushed paths hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push term in path: no path in output" not out_has 'txt'
pass_if "pre-push term in path: no term in output" leak_free

# 5f. A name in a rename (both path rename and rename with added term line).
new_push_pair
stage "$ws" old.txt 'clean content'
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" mv old.txt 'QX7741.txt'
git -C "$ws" commit -q --no-verify -m bad-rename-path
push_try "$ws"
pass_if "pre-push rename to term path: exit status" equals "$rc" 1
pass_if "pre-push rename to term path: output" out_has '^private_term_pushed: 1 pushed paths hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push rename to term path: no path in output" not out_has 'txt'
pass_if "pre-push rename to term path: no term in output" leak_free

new_push_pair
printf '%s\n' one two three four five six seven eight nine ten >"$ws/old.txt"
git -C "$ws" add old.txt
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" mv old.txt new.txt
printf '%s\n' 'Ünal Bergström' >>"$ws/new.txt"
git -C "$ws" add new.txt
git -C "$ws" commit -q --no-verify -m bad-rename-content
push_try "$ws"
pass_if "pre-push rename adding term line: exit status" equals "$rc" 1
pass_if "pre-push rename adding term line: output" out_has '^private_term_pushed@new.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push rename adding term line: no term in output" leak_free

# 5g. A line that is removed and held a name passes.
new_push_pair
printf '%s\n' 'keep' 'Zelda Quillfeather' 'also keep' >"$ws/existing.txt"
git -C "$ws" add existing.txt
git -C "$ws" commit -q --no-verify -m seed-legacy
git -C "$ws" push -q --no-verify origin main
printf '%s\n' 'keep' 'also keep' >"$ws/existing.txt"
git -C "$ws" add existing.txt
commit_try "$ws"
pass_if "pre-push remove term line: commit passes" equals "$rc" 0
push_try "$ws"
pass_if "pre-push remove term line: push passes" equals "$rc" 0
pass_if "pre-push remove term line: no term in output" leak_free

# 5h. A commit that adds a name and a later one that removes it is refused.
new_push_pair
stage "$ws" temp.txt '90817'
git -C "$ws" commit -q --no-verify -m add-term
stage "$ws" temp.txt 'cleaned up'
commit_try "$ws"
push_try "$ws"
pass_if "pre-push add then remove: exit status" equals "$rc" 1
pass_if "pre-push add then remove: output" out_has '^private_term_pushed@temp.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push add then remove: no term in output" leak_free

# 5i. Deletion of a ref passes.
new_push_pair
git -C "$ws" checkout -q -b to-delete
stage "$ws" ok.txt 'clean'
commit_try "$ws"
git -C "$ws" push -q origin to-delete
rc=0
git -C "$ws" push origin --delete to-delete >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push delete ref: exit status" equals "$rc" 0

# Deletion also passes directly with all-zero local sha (even with unreadable roster).
zero_sha="0000000000000000000000000000000000000000"
head_sha=$(git -C "$ws" rev-parse HEAD)
rc=0
printf 'refs/heads/gone %s refs/heads/gone %s\n' "$zero_sha" "$head_sha" \
  | (cd "$ws" && git config agents.roster "$scratch/r-none/*.json" && "$scratch/lib/hooks/pre-push" origin "$push_remote") >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push delete ref directly with unreadable roster: exit status" equals "$rc" 0
git -C "$ws" config --unset agents.roster

# 5j. A new ref (clean, with term, and unknown remote old commit).
new_push_pair
git -C "$ws" checkout -q -b new-clean
stage "$ws" a.txt 'clean branch commit'
commit_try "$ws"
rc=0
git -C "$ws" push -u origin new-clean >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push new ref clean: exit status" equals "$rc" 0

new_push_pair
git -C "$ws" checkout -q -b new-bad
stage "$ws" a.txt 'clean commit'
commit_try "$ws"
stage "$ws" b.txt 'MV-3302'
git -C "$ws" commit -q --no-verify -m bad-on-new
rc=0
git -C "$ws" push -u origin new-bad >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push new ref with term: exit status" equals "$rc" 1
pass_if "pre-push new ref with term: output" out_has '^private_term_pushed@b.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push new ref with term: no term in output" leak_free

# Unknown remote old commit falls back to new ref semantics.
unknown_sha="1111111111111111111111111111111111111111"
new_bad_sha=$(git -C "$ws" rev-parse HEAD)
rc=0
printf 'refs/heads/new-bad %s refs/heads/new-bad %s\n' "$new_bad_sha" "$unknown_sha" \
  | (cd "$ws" && "$scratch/lib/hooks/pre-push" origin "$push_remote") >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push unknown remote sha with term: exit status" equals "$rc" 1
pass_if "pre-push unknown remote sha with term: output" out_has '^private_term_pushed@b.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push unknown remote sha with term: no term in output" leak_free

# 5k. Unreadable roster without and with AP_DOOR, and readable roster with AP_DOOR.
new_push_pair
stage "$ws" clean.txt 'clean'
commit_try "$ws"
push_try "$ws" -c "agents.roster=$scratch/r-none/*.json"
pass_if "pre-push unreadable roster without AP_DOOR: exit status" equals "$rc" 1
pass_if "pre-push unreadable roster without AP_DOOR: message" out_has '^roster_unreadable'
pass_if "pre-push unreadable roster without AP_DOOR: no path" \
  not bash -c 'grep -vE "^(To |error: failed to push)" "$1" | grep -aqF "$2"' _ "$scratch/out" "$scratch"

rc=0
git -C "$ws" -c "agents.roster=$scratch/r-none/*.json" push >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push unreadable roster empty AP_DOOR: still refuses" equals "$rc" 1
rc=0
env AP_DOOR= git -C "$ws" -c "agents.roster=$scratch/r-none/*.json" push >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push unreadable roster blank AP_DOOR: still refuses" equals "$rc" 1

rc=0
env AP_DOOR="$scratch/door.sock" git -C "$ws" -c "agents.roster=$scratch/r-none/*.json" push >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push unreadable roster with AP_DOOR: exit status" equals "$rc" 0
pass_if "pre-push unreadable roster with AP_DOOR: one line notice" out_has 'did not run here'
pass_if "pre-push unreadable roster with AP_DOOR: no path" \
  not bash -c 'grep -vE "^(To |error: failed to push)" "$1" | grep -aqF "$2"' _ "$scratch/out" "$scratch"

new_push_pair
stage "$ws" bad.txt 'Zelda Quillfeather'
git -C "$ws" commit -q --no-verify -m bad
rc=0
env AP_DOOR="$scratch/door.sock" git -C "$ws" push >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push readable roster with AP_DOOR: still refuses" equals "$rc" 1
pass_if "pre-push readable roster with AP_DOOR: output" out_has '^private_term_pushed@bad.txt: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push readable roster with AP_DOOR: no term in output" leak_free

# 5l. commits_unreadable on malformed input.
new_push_pair
rc=0
printf 'not a valid ref line\n' \
  | (cd "$ws" && "$scratch/lib/hooks/pre-push" origin "$push_remote") >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push malformed input: exit status" equals "$rc" 1
pass_if "pre-push malformed input: commits_unreadable" out_has '^commits_unreadable'

# 5m. xtrace inherited.
new_push_pair
stage "$ws" x.txt 'Zelda Quillfeather'
git -C "$ws" commit -q --no-verify -m bad
runner=(env SHELLOPTS=xtrace git)
push_try "$ws"
runner=(git)
pass_if "pre-push xtrace inherited: refused" equals "$rc" 1
pass_if "pre-push xtrace inherited: no term in output" leak_free

# 5n. 500 clean commits take less than 5 seconds.
new_push_pair
base_500=$(git -C "$ws" rev-parse HEAD)
python3 - "$base_500" <<'PY' | git -C "$ws" fast-import --quiet
import sys
base = sys.argv[1]
for i in range(1, 501):
    content = "".join(f"clean line {i} item {j}\n" for j in range(20)).encode()
    parent = f"from {base}\n" if i == 1 else f"from :{i-1}\n"
    sys.stdout.buffer.write(
        (f"commit refs/heads/main\nmark :{i}\n"
         f"committer Test Agent <test-agent@example.invalid> {1700000000+i} +0000\n"
         f"data 12\ncommit {i:04d}\n"
         + parent +
         f"M 100644 inline dir/file_{i % 20}.txt\ndata {len(content)}\n").encode()
        + content + b"\n"
    )
PY
git -C "$ws" reset -q --hard main
pass_if "pre-push 500 commits count" equals "$(git -C "$ws" rev-list --count "${base_500}..HEAD")" 500
start_ns=$(date +%s%N)
push_try "$ws"
end_ns=$(date +%s%N)
elapsed_ms=$(( (end_ns - start_ns) / 1000000 ))
pass_if "pre-push 500 clean commits: passes" equals "$rc" 0
pass_if "pre-push 500 clean commits: under 5000ms (${elapsed_ms}ms)" test "$elapsed_ms" -lt 5000
printf 'test-git-config: 500 clean commits push took %d ms\n' "$elapsed_ms"

# 5o. Lone carriage return before a name: single commit, evil merge with fake header, and range diff.
new_push_pair
printf '1,clean\rZelda Quillfeather\n' >"$ws/cr.csv"
git -C "$ws" add cr.csv
git -C "$ws" commit -q --no-verify -m cr-single
push_try "$ws"
pass_if "pre-push lone CR single commit: exit status" equals "$rc" 1
pass_if "pre-push lone CR single commit: output" out_has '^private_term_pushed@cr\.csv: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push lone CR single commit: no term in output" leak_free

new_push_pair
printf 'a,b\nbase,line\n' >"$ws/cr-merge.csv"
git -C "$ws" add cr-merge.csv
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" checkout -q -b cr-side
printf 'a,b\nbase,line\nfrom,side\n' >"$ws/cr-merge.csv"
git -C "$ws" add cr-merge.csv
commit_try "$ws"
git -C "$ws" checkout -q main
printf 'a,b\nfrom,main\nbase,line\n' >"$ws/cr-merge.csv"
git -C "$ws" add cr-merge.csv
commit_try "$ws"
git -C "$ws" merge -q --no-commit --no-ff cr-side >/dev/null 2>&1 || true
printf 'a,b\nfrom,main\nbase,line\nfrom,side\n1\rdiff --cc fake\rQX7741\n' >"$ws/cr-merge.csv"
git -C "$ws" add cr-merge.csv
git -C "$ws" commit -q --no-verify -m cr-evil-merge
printf 'a,b\nfrom,main\nbase,line\nfrom,side\n' >"$ws/cr-merge.csv"
git -C "$ws" add cr-merge.csv
commit_try "$ws"
push_try "$ws"
pass_if "pre-push lone CR evil merge: exit status" equals "$rc" 1
pass_if "pre-push lone CR evil merge: output" out_has '^private_term_pushed@cr-merge\.csv: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push lone CR evil merge: no term in output" leak_free

# Force-push back to a commit before a cleanup: 0 commits in rev-list, only range diff runs.
new_push_pair
printf '1,clean\rMarta Vessel\n' >"$ws/cr-range.csv"
git -C "$ws" add cr-range.csv
git -C "$ws" commit -q --no-verify -m cr-range-add
cr_range_add=$(git -C "$ws" rev-parse HEAD)
git -C "$ws" push -q --no-verify origin main
printf '1,clean\n' >"$ws/cr-range.csv"
git -C "$ws" add cr-range.csv
commit_try "$ws"
git -C "$ws" push -q origin main
rc=0
git -C "$ws" push --force origin "${cr_range_add}:refs/heads/main" >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push lone CR range diff: exit status" equals "$rc" 1
pass_if "pre-push lone CR range diff: output" out_has '^private_term_pushed@cr-range\.csv: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push lone CR range diff: no term in output" leak_free

# 5p. Evil merge adding a term into a file with NUL bytes, removed by a later commit.
new_push_pair
printf 'line1\0a\nline2\0b\n' >"$ws/bin.dat"
git -C "$ws" add bin.dat
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" checkout -q -b bin-side
printf 'line1\0a\nline2\0b\nfrom-side\0s\n' >"$ws/bin.dat"
git -C "$ws" add bin.dat
commit_try "$ws"
git -C "$ws" checkout -q main
printf 'from-main\0m\nline1\0a\nline2\0b\n' >"$ws/bin.dat"
git -C "$ws" add bin.dat
commit_try "$ws"
git -C "$ws" merge -q --no-commit --no-ff bin-side >/dev/null 2>&1 || true
printf 'from-main\0m\nline1\0a\nline2\0b\nfrom-side\0s\nevil\0Zelda Quillfeather\n' >"$ws/bin.dat"
git -C "$ws" add bin.dat
git -C "$ws" commit -q --no-verify -m evil-bin-merge
printf 'from-main\0m\nline1\0a\nline2\0b\nfrom-side\0s\n' >"$ws/bin.dat"
git -C "$ws" add bin.dat
commit_try "$ws"
push_try "$ws"
pass_if "pre-push binary evil merge then remove: exit status" equals "$rc" 1
pass_if "pre-push binary evil merge then remove: output" out_has '^private_term_pushed@bin\.dat: 1 added lines hold a roster name or id \([0-9a-f]+\)$'
pass_if "pre-push binary evil merge then remove: no term in output" leak_free

# Control: a clean merge carrying a pre-existing term in a binary file from the remote parent passes.
new_push_pair
printf 'old\0MV-3302\n' >"$ws/pre.dat"
git -C "$ws" add pre.dat
git -C "$ws" commit -q --no-verify -m pre-bin-seed
git -C "$ws" push -q --no-verify origin main
git -C "$ws" checkout -q -b pre-bin-side
stage "$ws" s.txt 'clean side'
commit_try "$ws"
git -C "$ws" checkout -q main
stage "$ws" m.txt 'clean main'
commit_try "$ws"
git -C "$ws" merge -q --no-ff pre-bin-side -m clean-bin-merge
push_try "$ws"
pass_if "pre-push clean merge with remote binary term: passes" equals "$rc" 0
pass_if "pre-push clean merge with remote binary term: no term in output" leak_free

# 5q. mktemp failure is commits_unreadable even with AP_DOOR set.
new_push_pair
stage "$ws" clean.txt 'clean'
commit_try "$ws"
mkdir -p "$scratch/fakebin"
printf '#!/bin/sh\nexit 1\n' >"$scratch/fakebin/mktemp"
chmod 0755 "$scratch/fakebin/mktemp"
head_sha=$(git -C "$ws" rev-parse HEAD)
zero_sha="0000000000000000000000000000000000000000"
rc=0
printf 'refs/heads/main %s refs/heads/main %s\n' "$head_sha" "$zero_sha" \
  | (cd "$ws" && PATH="$scratch/fakebin:$PATH" AP_DOOR="$scratch/door.sock" "$scratch/lib/hooks/pre-push" origin "$push_remote") >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push mktemp fails with AP_DOOR: exit status" equals "$rc" 1
pass_if "pre-push mktemp fails with AP_DOOR: commits_unreadable" out_has '^commits_unreadable'

# 5r. KeyboardInterrupt during load_roster is not swallowed as an AP_DOOR pass.
py_body="$scratch/pre-push-body.py"
sed -n "/^python3 -I - .*<<'PY'/,/^PY$/p" "$repo_root/git/hooks/pre-push" | sed '1d;$d' >"$py_body"
pass_if "pre-push load_roster catches Exception not BaseException" \
  python3 - "$py_body" "$scratch/terms-int" "$scratch/refs-int" "$scratch/address-int" "$scratch/lib/hooks/private_forms.py" <<'PY'
import sys
body_path, terms_path, refs_path, address_path, forms_path = sys.argv[1:6]
open(address_path, "w").close()
with open(refs_path, "wb") as f:
    f.write(b"refs/heads/main " + b"a" * 40 + b" refs/heads/main " + b"0" * 40 + b"\n")
src = open(body_path, "r").read()
# Replace load_roster with one raising KeyboardInterrupt; verify AP_DOOR=1 does not return 4 (pass).
import os
os.environ["AP_DOOR"] = "1"
sys.argv = [body_path, terms_path, refs_path, "origin", address_path, forms_path]
ns = {}
try:
    exec(compile(src.replace("def load_roster(terms_path):", "def load_roster(terms_path):\n    raise KeyboardInterrupt()\n\ndef _orig_load_roster(terms_path):"), body_path, "exec"), ns)
except SystemExit as e:
    code = e.code
else:
    code = 0
sys.exit(0 if code == 3 else 1)
PY

# 5s. Remote URL (which may carry a credential) is not passed to python3.
new_push_pair
stage "$ws" clean.txt 'clean'
commit_try "$ws"
mkdir -p "$scratch/fakebin-py"
real_python3=$(command -v python3)
cat >"$scratch/fakebin-py/python3" <<SH
#!/bin/sh
printf '%s\n' "\$@" >"$scratch/py-argv"
exec "$real_python3" "\$@"
SH
chmod 0755 "$scratch/fakebin-py/python3"
head_sha=$(git -C "$ws" rev-parse HEAD)
zero_sha="0000000000000000000000000000000000000000"
fake_secret_url="https://user:FAKE_CREDENTIAL_998877@example.invalid/repo.git"
rc=0
printf 'refs/heads/main %s refs/heads/main %s\n' "$head_sha" "$zero_sha" \
  | (cd "$ws" && PATH="$scratch/fakebin-py:$PATH" "$scratch/lib/hooks/pre-push" origin "$fake_secret_url") >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push remote url not passed to python3: exit status" equals "$rc" 0
pass_if "pre-push remote url not passed to python3: wrapper recorded argv" test -s "$scratch/py-argv"
pass_if "pre-push remote url not passed to python3: argv excludes secret" \
  not grep -qF 'FAKE_CREDENTIAL_998877' "$scratch/py-argv"
pass_if "pre-push remote url not passed to python3: argv excludes url" \
  not grep -qF "$fake_secret_url" "$scratch/py-argv"

# 5t. Commit message (subject, body, empty commit), author/committer name, branch/tag names, annotated tag message.
meta_refused() { # description, expected line pattern
  pass_if "$1: exit status" equals "$rc" 1
  pass_if "$1: output" out_has "$2"
  pass_if "$1: no term in output" leak_free
}
new_push_pair
stage "$ws" s.txt 'clean'
git -C "$ws" commit -q --no-verify -m 'Zelda Quillfeather subject'
push_try "$ws"
meta_refused "pre-push commit subject" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
stage "$ws" b.txt 'clean'
git -C "$ws" commit -q --no-verify -m 'clean subject' -m 'body has QX7741'
push_try "$ws"
meta_refused "pre-push commit body" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
git -C "$ws" commit -q --no-verify --allow-empty -m 'empty Marta Vessel'
push_try "$ws"
meta_refused "pre-push empty commit message" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
stage "$ws" d.txt 'seed'
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" rm -q d.txt
git -C "$ws" commit -q --no-verify -m 'del MV-3302'
push_try "$ws"
meta_refused "pre-push deletion-only commit message" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
stage "$ws" a.txt 'clean'
GIT_AUTHOR_NAME='Zelda Quillfeather' git -C "$ws" commit -q --no-verify -m 'clean'
push_try "$ws"
meta_refused "pre-push author name" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
stage "$ws" c.txt 'clean'
GIT_COMMITTER_NAME='Ünal Bergström' git -C "$ws" commit -q --no-verify -m 'clean'
push_try "$ws"
meta_refused "pre-push committer name" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
rc=0
git -C "$ws" push origin HEAD:refs/heads/branch-90817 >"$scratch/out" 2>&1 || rc=$?
meta_refused "pre-push branch name" '^private_term_pushed: pushed ref name holds a roster name or id$'

new_push_pair
rc=0
git -C "$ws" push origin HEAD:refs/tags/tag-QX7741 >"$scratch/out" 2>&1 || rc=$?
meta_refused "pre-push lightweight tag name" '^private_term_pushed: pushed ref name holds a roster name or id$'

new_push_pair
git -C "$ws" tag -a v1-bad -m 'tag for Zelda Quillfeather'
rc=0
git -C "$ws" push origin v1-bad >"$scratch/out" 2>&1 || rc=$?
meta_refused "pre-push annotated tag message" '^private_term_pushed: annotated tag holds a roster name or id$'

new_push_pair
git -C "$ws" tag -a v1-ok -m 'clean release note'
rc=0
git -C "$ws" push origin v1-ok >"$scratch/out" 2>&1 || rc=$?
pass_if "pre-push clean annotated tag passes" equals "$rc" 0

new_push_pair
stage "$ws" ae.txt 'clean'
GIT_AUTHOR_EMAIL='Zelda Quillfeather@example.invalid' git -C "$ws" commit -q --no-verify -m 'clean'
push_try "$ws"
meta_refused "pre-push author email" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
stage "$ws" ce.txt 'clean'
GIT_COMMITTER_EMAIL='QX7741@example.invalid' git -C "$ws" commit -q --no-verify -m 'clean'
push_try "$ws"
meta_refused "pre-push committer email" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

new_push_pair
GIT_COMMITTER_NAME='Marta Vessel' git -C "$ws" tag -a v1-tagger-name -m 'clean note'
rc=0
git -C "$ws" push origin v1-tagger-name >"$scratch/out" 2>&1 || rc=$?
meta_refused "pre-push annotated tag tagger name" '^private_term_pushed: annotated tag holds a roster name or id$'

new_push_pair
GIT_COMMITTER_EMAIL='MV-3302@example.invalid' git -C "$ws" tag -a v1-tagger-email -m 'clean note'
rc=0
git -C "$ws" push origin v1-tagger-email >"$scratch/out" 2>&1 || rc=$?
meta_refused "pre-push annotated tag tagger email" '^private_term_pushed: annotated tag holds a roster name or id$'

new_push_pair
git -C "$ws" config i18n.logOutputEncoding ISO-8859-1
stage "$ws" enc.txt 'clean'
git -C "$ws" commit -q --no-verify -m 'Ünal Bergström'
push_try "$ws"
meta_refused "pre-push non-UTF-8 logOutputEncoding" '^private_term_pushed: commit message, author or committer holds a roster name or id \([0-9a-f]+\)$'

# --- 5y. the form rule: invented values, in parts, so that this file passes its own check -----
mobile="010-""0283-5163"
rrn="990909-""3482915"
key="s""k-q7Rz2Lx9q7Rz2Lx9q7Rz2Lx9q7Rz2Lx9"
printf '%s\n' "$mobile" "$rrn" "$key" >>"$scratch/leakterms"
form_refused() { # description, code, path, count, form, how the line ends
  pass_if "$1: exit status" equals "$rc" 1
  pass_if "$1: output" out_has "^$2@$3: $4 added lines hold the form $5${6:-}\$"
  pass_if "$1: the way out is told once" equals "$(grep -c '^private_form: ' "$scratch/out" || true)" 1
  pass_if "$1: no value in the output" leak_free
}

new_ws
stage "$ws" a.txt "call $mobile"
commit_try "$ws"
form_refused "form: a mobile number staged" private_form_staged a.txt 1 kr_mobile
pass_if "form: nothing but the refusal and the way out" equals "$(out_lines)" 2
stage "$ws" a.txt "$rrn"$'\n'"$rrn and $mobile"
commit_try "$ws"
form_refused "form: resident numbers staged" private_form_staged a.txt 2 rrn
stage "$ws" a.txt "$key"
commit_try "$ws"
form_refused "form: a key staged" private_form_staged a.txt 1 model_key
stage "$ws" a.txt "$mobile and Zelda Quillfeather"
commit_try "$ws"
form_refused "form: beside a name" private_form_staged a.txt 1 kr_mobile
pass_if "form: beside a name, the name is told too" out_has '^private_term_staged@a.txt: 1 added lines'
stage "$ws" a.txt $'010-0000-0000 010-1234-5678 01000000000\n000000-0000000'
commit_try "$ws"
pass_if "form: zeros and 1234-5678 pass" equals "$rc" 0

# A path that holds a term is not shown.
new_ws
stage "$ws" 'Zelda Quillfeather.txt' "$mobile"
commit_try "$ws"
pass_if "form: a path with a term is refused" out_has '^private_form_staged: 1 added lines hold the form kr_mobile$'
pass_if "form: a path with a term is not shown" leak_free

# Nor is a path that holds a form itself: beside a form, beside a name, and at a file of bad format.
number=${mobile//-/}
printf '%s\n' "$number" >>"$scratch/leakterms"
new_push_pair
stage "$ws" "$number.txt" "$rrn"$'\n''Zelda Quillfeather'
commit_try "$ws"
pass_if "form: a path with a form is refused" out_has '^private_form_staged: 1 added lines hold the form rrn$'
pass_if "form: a path with a form, beside a name" out_has '^private_term_staged: 1 added lines hold a roster name or id$'
pass_if "form: a path with a form is not shown" leak_free
git -C "$ws" commit -q --no-verify -m bypass
push_try "$ws"
pass_if "form: a pushed path with a form is refused" out_has '^private_form_pushed: 1 added lines hold the form rrn '
pass_if "form: a pushed path with a form, beside a name" out_has '^private_term_pushed: 1 added lines hold a roster name or id '
pass_if "form: a pushed path with a form is not shown" leak_free

# What stands in a file already is no new line: another line changes, the file gets another name.
new_push_pair
printf '%s\n' "$mobile" two three four five six seven >"$ws/old.txt"
git -C "$ws" add old.txt
git -C "$ws" commit -q --no-verify -m seed-form
git -C "$ws" push -q --no-verify origin main
printf 'eight\n' >>"$ws/old.txt"
git -C "$ws" add old.txt
commit_try "$ws"
pass_if "form: a change beside an old line passes" equals "$rc" 0
git -C "$ws" mv old.txt new.txt
commit_try "$ws"
pass_if "form: a renamed file passes" equals "$rc" 0
push_try "$ws"
pass_if "form: a push of both passes" equals "$rc" 0

# The file of forms is missing or broken: refused.
for broken in absent 'def' '' 'raise SystemExit(0)'; do
  cp "$repo_root/git/hooks/private_forms.py" "$scratch/lib/hooks/"
  new_push_pair
  if [[ "$broken" == absent ]]; then rm "$scratch/lib/hooks/private_forms.py"; else printf '%s\n' "$broken" >"$scratch/lib/hooks/private_forms.py"; fi
  stage "$ws" c.txt clean
  commit_try "$ws"
  refused_with "form: private_forms.py '$broken': commit" '^forms_unreadable: ' 1
  git -C "$ws" commit -q --no-verify -m clean
  push_try "$ws"
  pass_if "form: private_forms.py '$broken': push refused" equals "$rc" 1
  pass_if "form: private_forms.py '$broken': push says why" out_has '^forms_unreadable: '
  runner=(env AP_DOOR=1 git)
  push_try "$ws" -c "agents.roster=$scratch/nowhere/*.json"
  runner=(git)
  pass_if "form: private_forms.py '$broken': push refused behind AP_DOOR" equals "$rc" 1
  pass_if "form: private_forms.py '$broken': push says why behind AP_DOOR" out_has '^forms_unreadable: '
done
cp "$repo_root/git/hooks/private_forms.py" "$scratch/lib/hooks/"

# A push: past the commit hook, added and taken out again, behind AP_DOOR without a roster.
new_push_pair
stage "$ws" b.txt "$mobile"
git -C "$ws" commit -q --no-verify -m bypass
stage "$ws" b.txt clean
commit_try "$ws"
push_try "$ws"
form_refused "form: pushed, though taken out later" private_form_pushed b.txt 1 kr_mobile ' \([0-9a-f]+\)'
runner=(env AP_DOOR=1 git)
push_try "$ws" -c "agents.roster=$scratch/nowhere/*.json"
runner=(git)
pass_if "form: behind AP_DOOR without a roster: refused" equals "$rc" 1
pass_if "form: behind AP_DOOR without a roster: no path" out_has '^private_form_pushed: 1 added lines hold the form kr_mobile '
pass_if "form: behind AP_DOOR without a roster: no value" leak_free

# A branch that takes in main, where a fixture stands already, brings nothing new, with or without a
# conflict; a line that the merge itself adds is new.
new_push_pair
stage "$ws" base.txt base
commit_try "$ws"
git -C "$ws" push -q origin main
git -C "$ws" checkout -q -b side
stage "$ws" base.txt side
commit_try "$ws"
git -C "$ws" push -q origin side
git -C "$ws" checkout -q main
stage "$ws" base.txt main
stage "$ws" fixture.txt "$mobile"
git -C "$ws" commit -q --no-verify -m fixture
git -C "$ws" push -q --no-verify origin main
git -C "$ws" checkout -q side
git -C "$ws" merge -q --no-edit main >/dev/null 2>&1 || true
stage "$ws" base.txt both
commit_try "$ws"
pass_if "form: the commit that ends a merge passes" equals "$rc" 0
rc=0
git -C "$ws" push -q origin side >"$scratch/out" 2>&1 || rc=$?
pass_if "form: a push that takes in main passes" equals "$rc" 0
git -C "$ws" checkout -q -b side2 side~1
git -C "$ws" merge -q --no-edit main >/dev/null 2>&1 || true
stage "$ws" base.txt "both $rrn"
git -C "$ws" commit -q --no-verify -m merge
rc=0
git -C "$ws" push -q origin side2 >"$scratch/out" 2>&1 || rc=$?
form_refused "form: a line that a merge adds" private_form_pushed base.txt 1 rrn ' \([0-9a-f]+\)'

# --- 5x. the public repositories: no push without a readable roster -------------
pass_if "clones file: agents.publicRepository are those that github/repositories.json calls public" \
  equals "$(git config --file "$repo_root/git/clones.gitconfig" --get-all agents.publicRepository | sort | paste -sd ' ')" \
  "$(python3 -c 'import json, sys; print(*sorted(r for r, v in json.load(open(sys.argv[1]))["visibility"].items() if v == "public"))' \
    "$repo_root/../github/repositories.json")"
new_push_pair
stage "$ws" c.txt clean
commit_try "$ws"
door_push() { # address: gives the hook a clean push behind AP_DOOR without a roster
  rc=0
  (cd "$ws" && printf 'refs/heads/main %s refs/heads/main %040d\n' "$(git rev-parse HEAD)" 0 \
    | AP_DOOR=1 GIT_CONFIG_COUNT=1 GIT_CONFIG_KEY_0=agents.roster GIT_CONFIG_VALUE_0="$scratch/nowhere/*.json" \
      "$scratch/lib/hooks/pre-push" origin "$1") >"$scratch/out" 2>&1 || rc=$?
}
while IFS= read -r public; do
  if git config --file "$repo_root/git/clones.gitconfig" --get-all agents.publicRoot | grep -q "^$public "; then
    for address in "https://github.com/$public.git" "git@github.com:$public.git"; do
      door_push "$address"
      refused_with "public $address: AP_DOOR with an unreadable roster (root rule first)" '^foreign_history: ' 1
    done
    door_push "https://github.com/$public/tree/main"
    refused_with "public https://github.com/$public/tree/main: AP_DOOR with an unreadable roster (root rule first)" '^address_unclear: ' 1
    continue
  fi
  for address in "https://github.com/$public.git" "git@github.com:$public.git" "https://github.com/$public/tree/main"; do
    door_push "$address"
    refused_with "public $address: AP_DOOR with an unreadable roster" '^roster_unreadable: ' 1
  done
done < <(git config --file "$repo_root/git/clones.gitconfig" --get-all agents.publicRepository)
door_push "https://github.com/park-kyungchan/academy-platform.git"
pass_if "private repository: AP_DOOR with an unreadable roster passes" equals "$rc" 0
pass_if "private repository: AP_DOOR with an unreadable roster is told" out_has 'did not run here'

# --- 5z. pre-push: the root rule of agents.publicRoot --------------------------
listed=park-kyungchan/academy-tools
pass_if "clones file: the listed repository and its value" \
  bash -c '[[ "$1" == "park-kyungchan/academy-tools 380b1c3b2b48cefe079a876a1a020f8c4d482ec6" ]]' _ \
  "$(git config --file "$repo_root/git/clones.gitconfig" --get-all agents.publicRoot)"
record_root() { git config --file "$scratch/lib/clones.gitconfig" --replace-all agents.publicRoot "$listed $1"; }

# A stand-in for ssh: a real push to the GitHub address ends in a local bare repository.
tools_remote="$scratch/other/tools.git"
cat >"$scratch/fake-ssh" <<SH
#!/bin/sh
for last; do :; done
case "\$last" in git-receive-pack*) exec git-receive-pack "$tools_remote" ;; esac
exit 1
SH
chmod 0755 "$scratch/fake-ssh"

new_tools() { # a new history with one root and an old, private one with another
  case_number=$((case_number + 1))
  rm -rf -- "$tools_remote"
  git init -q --bare -b main "$tools_remote"
  tools="$scratch/work/tools-$case_number"
  make_repo "$tools"
  git -C "$tools" commit -q --allow-empty --no-verify -m 'second of the new history'
  tools_root=$(git -C "$tools" rev-list --max-parents=0 HEAD)
  git -C "$tools" checkout -q --orphan old
  git -C "$tools" commit -q --allow-empty --no-verify -m 'root of the old private history'
  git -C "$tools" commit -q --allow-empty --no-verify -m 'more of the old private history'
  git -C "$tools" checkout -q main
  git -C "$tools" remote add origin "git@github.com:$listed.git"
  record_root "$tools_root"
}
tools_push() { # git options and push arguments, in $tools
  rc=0
  GIT_SSH_COMMAND="$scratch/fake-ssh" "${runner[@]}" -C "$tools" "$@" >"$scratch/out" 2>&1 || rc=$?
}
tools_refused() { # description, code
  pass_if "$1: refused" not equals "$rc" 0
  pass_if "$1: says $2" out_has "^$2: "
  pass_if "$1: nothing arrived" equals "$(git -C "$tools_remote" for-each-ref | grep -c '' || true)" "${3:-0}"
}

new_tools
tools_push push origin main
pass_if "root rule: the new history passes" equals "$rc" 0
pass_if "root rule: the new history arrived" \
  equals "$(git -C "$tools_remote" rev-parse main)" "$(git -C "$tools" rev-parse main)"
stage "$tools" term.txt 'Zelda Quillfeather'
git -C "$tools" commit -q --no-verify -m bypass
tools_push push origin main
pass_if "root rule: the roster check still runs after it" out_has '^private_term_pushed@term.txt: 1 added lines'
pass_if "root rule: roster check: exit status" not equals "$rc" 0
git -C "$tools" reset -q --hard HEAD~1

tools_push push origin old
tools_refused "root rule: an old branch" foreign_history 1
tools_push push origin main:side old:main2
tools_refused "root rule: an old branch beside a good one" foreign_history 1
git -C "$tools" tag old-light old
tools_push push origin old-light
tools_refused "root rule: a lightweight tag on the old history" foreign_history 1
git -C "$tools" tag -a -m note old-note old
tools_push push origin old-note
tools_refused "root rule: an annotated tag on the old history" foreign_history 1
git -C "$tools" checkout -q -b merged main
git -C "$tools" merge -q --no-verify --allow-unrelated-histories -m 'both histories' old
tools_push push origin merged
tools_refused "root rule: the old history merged into a new branch" foreign_history 1

# What makes the old history look new to Git does not help: a replacement, a graft.
git -C "$tools" replace --graft "$(git -C "$tools" rev-list --max-parents=0 old)" "$tools_root"
pass_if "(control) with the replacement Git sees one root" \
  equals "$(git -C "$tools" rev-list --max-parents=0 old)" "$tools_root"
tools_push push origin old
tools_refused "root rule: a replaced root" foreign_history 1
git -C "$tools" replace -d "$(git -C "$tools" replace -l)" >/dev/null
printf '%s %s\n' "$(git -C "$tools" rev-list --max-parents=0 old)" "$tools_root" >"$tools/.git/info/grafts"
tools_push push origin old
tools_refused "root rule: a grafted root" foreign_history 1
rm "$tools/.git/info/grafts"

git -C "$tools" tag a-tree "$(git -C "$tools" rev-parse 'main^{tree}')"
tools_push push origin a-tree
tools_refused "root rule: a tag on something that is no commit" commits_unreadable 1
lost=$(git -C "$tools" rev-parse old~1)
mv "$tools/.git/objects/${lost:0:2}/${lost:2}" "$scratch/lost-object"
tools_push push origin old
tools_refused "root rule: an object that cannot be read" commits_unreadable 1
mv "$scratch/lost-object" "$tools/.git/objects/${lost:0:2}/${lost:2}"

tools_push push origin main:gone
tools_push push origin :gone
pass_if "root rule: a deletion passes" equals "$rc" 0

# A shallow clone, whose cut commit looks like a root.
full=$tools
tools="$scratch/work/tools-shallow"
git clone -q --depth 1 "file://$full" "$tools"
git -C "$tools" remote set-url origin "git@github.com:$listed.git"
record_root "$(git -C "$tools" rev-parse HEAD)"
tools_push push origin HEAD:shallow
tools_refused "root rule: a shallow clone" shallow_history 1

# No recorded root yet: nothing but a deletion passes, and a second value in the clone does not loosen it.
new_tools
git -C "$tools" push -q "$tools_remote" main:gone
for value in PENDING_ROOT "${tools_root:0:12}" ''; do
  record_root "$value"
  tools_push push origin main
  tools_refused "root rule: recorded value '${value:0:7}'" public_root_pending 1
done
tools_push -c "agents.publicRoot=$listed $tools_root" push origin main
tools_refused "root rule: a second value beside the pending one" public_root_pending 1
tools_push push origin :gone
pass_if "root rule: a deletion passes while the root is pending" equals "$rc" 0
record_root "$tools_root"
tools_push -c "agents.publicRoot=$listed $(git -C "$tools" rev-list --max-parents=0 old)" push origin old
tools_refused "root rule: a second root beside the recorded one" foreign_history

# The roster cannot be read: refused, also behind AP_DOOR; the root rule comes first.
runner=(env AP_DOOR=1 git)
tools_push -c "agents.roster=$scratch/nowhere/*.json" push origin main
tools_refused "root rule: AP_DOOR with an unreadable roster" roster_unreadable
tools_push -c "agents.roster=$scratch/nowhere/*.json" push origin old
tools_refused "root rule: AP_DOOR, unreadable roster, old history" foreign_history
runner=(git)

# Every form of the address, given to the hook as Git gives it.
address_try() { # address, branch
  local sha
  sha=$(git -C "$tools" rev-parse "$2")
  rc=0
  (cd "$tools" && printf 'refs/heads/%s %s refs/heads/%s %040d\n' "$2" "$sha" "$2" 0 \
    | "$scratch/lib/hooks/pre-push" origin "$1") >"$scratch/out" 2>&1 || rc=$?
}
for address in "https://github.com/$listed" "https://github.com/$listed.git" "https://github.com/$listed/" \
    "https://github.com/$listed.git/" "http://github.com/$listed" "HTTPS://GitHub.com/Park-KyungChan/Academy-Tools.GIT" \
    "https://someone@github.com/$listed" "https://x-access-token:not-a-token@github.com/$listed.git" \
    "https://www.github.com/$listed" "https://github.com:443/$listed.git" "https://github.com//$listed" \
    "https://github.com/x/../$listed" "https://github.com/park%2Dkyungchan/academy-tools" \
    "ssh://git@github.com/$listed.git" "ssh://git@github.com:22/$listed" "ssh://git@ssh.github.com:443/$listed.git" \
    "git+ssh://git@github.com/$listed" "git@github.com:$listed.git" "git@github.com:$listed" "git@github.com:/$listed/" \
    "github.com:$listed" "git@GitHub.com:PARK-KYUNGCHAN/ACADEMY-TOOLS" "git://github.com/$listed.git" \
    "git@my-alias:$listed.git"; do
  address_try "$address" old
  pass_if "address $address: old history refused" equals "$rc" 1
  pass_if "address $address: foreign_history alone" equals "$(sed 's/:.*//' "$scratch/out")" foreign_history
  address_try "$address" main
  pass_if "address $address: new history passes" equals "$rc" 0
done
for address in "ext::ssh git@github.com %S /$listed.git" "https://github.com/$listed/tree/main" \
    "https://relay.example.invalid/github.com/$listed.git" "https::https://github.com/$listed" \
    "https://someone:a%2Fb@github.com/$listed"; do
  address_try "$address" main
  pass_if "address $address: refused" equals "$rc" 1
  pass_if "address $address: address_unclear alone" equals "$(sed 's/:.*//' "$scratch/out")" address_unclear
done
pass_if "address: no login in the output" not out_has 'someone|a%2Fb'
for address in "https://github.com/$listed-old" "https://github.com/park-kyungchan/lifecycle-platform.git" \
    "git@github.com:other/academy-tools.git" "$scratch/other/plain.git"; do
  address_try "$address" old
  pass_if "address $address: another repository keeps the roster check alone" equals "$rc" 0
done

# A clone outside every scope gets the hooks by its remote, read here from the system file itself.
outside_n=0
for address in "https://github.com/$listed" "https://github.com/$listed.git" "https://github.com/$listed/" \
    "https://x-access-token:not-a-token@github.com/$listed.git" "ssh://git@github.com/$listed.git" \
    "ssh://git@github.com:22/$listed" "git@github.com:$listed.git" "git@github.com:$listed"; do
  outside_n=$((outside_n + 1))
  outside="$scratch/other/tools-outside-$outside_n"
  make_repo "$outside"
  git -C "$outside" remote add upstream "$address"
  pass_if "outside clone, $address: hooksPath" \
    equals "$(env -u GIT_CONFIG_NOSYSTEM GIT_CONFIG_SYSTEM="$scratch/lib/system.gitconfig" GIT_CONFIG_GLOBAL=/dev/null \
      git -C "$outside" config --get core.hooksPath || true)" "$scratch/lib/hooks"
done
tools="$scratch/other/tools-outside-7"
git -C "$tools" commit -q --allow-empty -m 'root rule from outside'
record_root "$(git -C "$full" rev-parse old)"
tools_push push upstream main
tools_refused "outside clone: a real push" foreign_history
outside="$scratch/other/tools-outside-other"
make_repo "$outside"
git -C "$outside" remote add origin "https://github.com/$listed-old.git"
pass_if "outside clone of another repository: no hooksPath" \
  equals "$(git -C "$outside" config --get core.hooksPath || true)" ""
rewrite "$repo_root/git/clones.gitconfig" "$scratch/lib/clones.gitconfig"

# --- 6. work/studio-* scope and two roster files (roster.json + roster-studio.json) ---
mkdir -p "$scratch/two-rosters" "$scratch/only-first" "$scratch/only-second"
cp "$scratch/roster/students-a.json" "$scratch/two-rosters/roster.json"
cat >"$scratch/two-rosters/roster-studio.json" <<'JSON'
[
  {"student_name": "Qexel Vorn"},
  {"student_id": "999-0000-0123"},
  {"student_id": "99900000123"}
]
JSON
cp "$scratch/two-rosters/roster.json" "$scratch/only-first/roster.json"
cp "$scratch/two-rosters/roster-studio.json" "$scratch/only-second/roster-studio.json"
printf '%s\n' 'Qexel Vorn' '999-0000-0123' '99900000123' >>"$scratch/leakterms"

for studio_repo in "$scratch/work/studio-x" "$scratch/root-workspace/work/studio-x"; do
  make_repo "$studio_repo"
  pass_if "studio scope $studio_repo: hooksPath" \
    equals "$(git -C "$studio_repo" config --get core.hooksPath || true)" "$scratch/lib/hooks"
  pass_if "studio scope $studio_repo: scope is clones.gitconfig" \
    equals "$(git -C "$studio_repo" config --show-origin --get core.hooksPath | cut -f1)" "file:$scratch/lib/clones.gitconfig"
done

studio_ws="$scratch/work/studio-x"
stage "$studio_ws" s2.txt 'line with Qexel Vorn'
commit_try "$studio_ws" -c "agents.roster=$scratch/two-rosters/roster*.json"
refused_with "studio-x commit with second roster term" '^private_term_staged@s2.txt: 1 added lines' 1
git -C "$studio_ws" reset -q && rm -f "$studio_ws/s2.txt"

stage "$studio_ws" s1.txt 'line with Zelda Quillfeather'
commit_try "$studio_ws" -c "agents.roster=$scratch/two-rosters/roster*.json"
refused_with "studio-x commit with first roster term" '^private_term_staged@s1.txt: 1 added lines' 1
git -C "$studio_ws" reset -q && rm -f "$studio_ws/s1.txt"

stage "$studio_ws" clean.txt 'ordinary studio line'
commit_try "$studio_ws" -c "agents.roster=$scratch/two-rosters/roster*.json"
pass_if "studio-x clean commit passes" equals "$rc" 0

# With only roster.json present, both commit and push hooks still work.
studio_only1="$scratch/work/studio-only1"
push_remote1="$scratch/other/studio-only1.git"
git init -q --bare -b main "$push_remote1"
make_repo "$studio_only1"
git -C "$studio_only1" remote add origin "$push_remote1"
git -C "$studio_only1" push -q -u origin main
stage "$studio_only1" a.txt 'Zelda Quillfeather'
commit_try "$studio_only1" -c "agents.roster=$scratch/only-first/roster*.json"
refused_with "only roster.json: commit refuses first term" '^private_term_staged@a.txt: 1 added lines' 1
git -C "$studio_only1" commit -q --no-verify -m bypass1
push_try "$studio_only1" -c "agents.roster=$scratch/only-first/roster*.json"
pass_if "only roster.json: push refuses first term" equals "$rc" 1
pass_if "only roster.json: push no term leaked" leak_free

# With only roster-studio.json present, both commit and push hooks still work.
studio_only2="$scratch/work/studio-only2"
push_remote2="$scratch/other/studio-only2.git"
git init -q --bare -b main "$push_remote2"
make_repo "$studio_only2"
git -C "$studio_only2" remote add origin "$push_remote2"
git -C "$studio_only2" push -q -u origin main
stage "$studio_only2" b.txt '99900000123'
commit_try "$studio_only2" -c "agents.roster=$scratch/only-second/roster*.json"
refused_with "only roster-studio.json: commit refuses second term" '^private_term_staged@b.txt: 1 added lines' 1
git -C "$studio_only2" commit -q --no-verify -m bypass2
push_try "$studio_only2" -c "agents.roster=$scratch/only-second/roster*.json"
pass_if "only roster-studio.json: push refuses second term" equals "$rc" 1
pass_if "only roster-studio.json: push no term leaked" leak_free

# --- 7. pre-commit: rustfmt check for staged .rs files -------------------------
# Probe whether rustfmt really formats from / in this environment.
rustfmt_judges=0
if command -v rustfmt >/dev/null 2>&1; then
  probe_out=$(printf 'fn main(){let x=1;}\n' | (cd / && RUSTUP_AUTO_INSTALL=0 rustfmt --edition 2024 --check 2>/dev/null)) || true
  [[ "$probe_out" == "Diff in"* ]] && rustfmt_judges=1
fi
if (( rustfmt_judges == 0 )); then
  printf 'test-git-config: rustfmt does not format from /; judging rustfmt cases skipped\n'
fi

if (( rustfmt_judges == 1 )); then
# Badly formatted staged .rs is refused and named; formatted passes.
new_ws
stage "$ws" bad.rs 'fn main(){let x=1;}'
commit_try "$ws"
refused_with "rustfmt: badly formatted staged .rs refused" '^not_formatted@bad\.rs: run rustfmt --edition 2024 bad\.rs$' 1
stage "$ws" bad.rs $'fn main() {\n    let x = 1;\n}'
commit_try "$ws"
pass_if "rustfmt: formatted staged .rs passes" equals "$rc" 0
pass_if "rustfmt: formatted staged .rs prints nothing" equals "$(out_lines)" 0

# Staged content decides, not the working copy.
new_ws
stage "$ws" staged_good.rs $'fn main() {\n    let x = 1;\n}'
printf '%s\n' 'fn main(){let x=1;}' >"$ws/staged_good.rs"
commit_try "$ws"
pass_if "rustfmt: staged good, working copy bad passes" equals "$rc" 0

new_ws
stage "$ws" staged_bad.rs 'fn main(){let x=1;}'
printf '%s\n' $'fn main() {\n    let x = 1;\n}' >"$ws/staged_bad.rs"
commit_try "$ws"
refused_with "rustfmt: staged bad, working copy good refused" '^not_formatted@staged_bad\.rs: run rustfmt --edition 2024 staged_bad\.rs$' 1

# A path starting with "0:" is read from stage 0 by its own name, not stripped.
new_ws
stage "$ws" 'bar.rs' $'fn main() {\n    let x = 1;\n}'
stage "$ws" '0:bar.rs' 'fn main(){let x=1;}'
commit_try "$ws"
refused_with "rustfmt: path starting with 0: refused by its own name" '^not_formatted@0:bar\.rs: run rustfmt --edition 2024 0:bar\.rs$' 1

# A path with a space works.
new_ws
mkdir -p "$ws/dir with space"
stage "$ws" 'dir with space/my file.rs' 'fn main(){let x=1;}'
commit_try "$ws"
refused_with "rustfmt: path with space refused" '^not_formatted@dir with space/my file\.rs: run rustfmt --edition 2024 dir with space/my file\.rs$' 1

# A roster hit with a bad .rs file beside it is still refused.
new_ws
stage "$ws" 'Zelda Quillfeather.rs' 'fn main(){let x=1;}'
stage "$ws" other.rs 'fn main(){let y=2;}'
commit_try "$ws"
refused_with "rustfmt: roster path with bad .rs beside it" '^private_term_staged|^not_formatted' 2
pass_if "rustfmt: roster path count line present" out_has '^private_term_staged: 1 staged paths hold a roster name or id$'
pass_if "rustfmt: bad .rs beside roster path reported" out_has '^not_formatted@other\.rs: run rustfmt --edition 2024 other\.rs$'
pass_if "rustfmt: no term leaked with bad .rs beside it" leak_free

# A bad file and a generated file staged together: refused, refusal before notice.
new_ws
stage "$ws" bad_beside.rs 'fn main(){let x=1;}'
stage "$ws" gen_beside.rs $'// Generated by ont-gen from a schema\nfn main(){let x=1;}'
commit_try "$ws"
refused_with "rustfmt: bad and generated staged together" '^not_formatted@bad_beside\.rs:|^format_not_checked: 1 staged \.rs files \(generated, not parsed, or rustfmt did not run\); the hosted check decides$' 2
pass_if "rustfmt: bad and generated: not_formatted before format_not_checked" \
  bash -c '[[ "$(sed -n "1p" "$1")" == not_formatted@bad_beside.rs:* && "$(sed -n "2p" "$1")" == "format_not_checked: 1 staged .rs files (generated, not parsed, or rustfmt did not run); the hosted check decides" ]]' _ "$scratch/out"

new_ws
stage "$ws" not_first.rs $'fn main(){let x=1;}\n// Generated by ont-gen from a schema'
commit_try "$ws"
refused_with "rustfmt: generated marker on second line refused" '^not_formatted@not_first\.rs: run rustfmt --edition 2024 not_first\.rs$' 1

# A worktree rust-toolchain.toml cannot choose the formatter (when rustfmt is a rustup proxy).
rustfmt_path=$(command -v rustfmt || true)
if [[ -n "$rustfmt_path" && "$(basename "$(readlink -f "$rustfmt_path")")" == rustup ]]; then
  new_ws
  fake_tc="$scratch/fake-toolchain"
  mkdir -p "$fake_tc/bin"
  tc_marker="$scratch/fake-rustfmt-ran"
  cat >"$fake_tc/bin/rustfmt" <<SH
#!/bin/sh
printf 'ran\n' >"$tc_marker"
exit 0
SH
  chmod 0755 "$fake_tc/bin/rustfmt"
  printf '[toolchain]\npath = "%s"\n' "$fake_tc" >"$ws/rust-toolchain.toml"
  stage "$ws" tc.rs 'fn main(){let x=1;}'
  commit_try "$ws"
  refused_with "rustfmt: rust-toolchain.toml does not choose formatter" '^not_formatted@tc\.rs: run rustfmt --edition 2024 tc\.rs$' 1
  pass_if "rustfmt: scratch toolchain rustfmt did not run" not test -e "$tc_marker"
else
  printf 'test-git-config: rustfmt is not a rustup proxy; rust-toolchain.toml case skipped\n'
fi
fi

# Unparseable .rs file passes.
new_ws
stage "$ws" broken.rs 'fn main( { let ='
commit_try "$ws"
pass_if "rustfmt: unparseable .rs passes" equals "$rc" 0
pass_if "rustfmt: unparseable .rs prints format_not_checked" \
  out_has '^format_not_checked: 1 staged \.rs files \(generated, not parsed, or rustfmt did not run\); the hosted check decides$'
pass_if "rustfmt: unparseable .rs line count" equals "$(out_lines)" 1

# Deleted .rs file passes.
new_ws
stage "$ws" gone.rs 'fn main(){let x=1;}'
git -C "$ws" commit -q --no-verify -m seed-bad-rs
git -C "$ws" rm -q gone.rs
commit_try "$ws"
pass_if "rustfmt: deleted .rs passes" equals "$rc" 0

# Without rustfmt on PATH a badly formatted .rs file passes.
new_ws
stage "$ws" norustfmt.rs 'fn main(){let x=1;}'
no_rustfmt_bin="$scratch/no-rustfmt-bin"
python3 - "$no_rustfmt_bin" <<'PY'
import os, sys
dst = sys.argv[1]
os.makedirs(dst, exist_ok=True)
for d in os.environ.get("PATH", "").split(":"):
    if not d or not os.path.isdir(d):
        continue
    for name in os.listdir(d):
        if name == "rustfmt":
            continue
        target = os.path.join(dst, name)
        if os.path.lexists(target):
            continue
        src = os.path.join(d, name)
        if os.path.isfile(src) and os.access(src, os.X_OK):
            os.symlink(src, target)
PY
runner=(env "PATH=$no_rustfmt_bin" git)
commit_try "$ws"
runner=(git)
pass_if "rustfmt: missing rustfmt passes bad .rs" equals "$rc" 0
pass_if "rustfmt: missing rustfmt prints format_not_checked" \
  out_has '^format_not_checked: 1 staged \.rs files \(generated, not parsed, or rustfmt did not run\); the hosted check decides$'
pass_if "rustfmt: missing rustfmt line count" equals "$(out_lines)" 1

# A roster hit alone is still refused without a format line.
new_ws
stage "$ws" 'Zelda Quillfeather.rs' 'fn main(){let x=1;}'
commit_try "$ws"
refused_with "rustfmt: roster path alone still refused without format line" \
  '^private_term_staged: 1 staged paths hold a roster name or id$' 1
pass_if "rustfmt: roster path not printed" not out_has 'not_formatted'

# A generated file (first line starts with "// Generated by ") passes.
new_ws
stage "$ws" generated.rs $'// Generated by ont-gen from a schema\nfn main(){let x=1;}'
commit_try "$ws"
pass_if "rustfmt: generated .rs passes" equals "$rc" 0
pass_if "rustfmt: generated .rs prints format_not_checked" \
  out_has '^format_not_checked: 1 staged \.rs files \(generated, not parsed, or rustfmt did not run\); the hosted check decides$'
pass_if "rustfmt: generated .rs line count" equals "$(out_lines)" 1

# --- 8. the quick check and the wrap, after the guard ---------------------------
# A repository without the mode is asked nothing (every push above). One with it is refused until its tree is noted.
long="- R1: $(printf 'alpha %.0s' {1..55})first. Second."
new_push_pair
stage "$ws" check 'quick_record() {'
commit_try "$ws"
push_try "$ws"
pass_if "quick: a tree that was not checked is refused" equals "$rc" 1
pass_if "quick: the refusal names the command" out_has '^quick_check_missing: run \./check quick '
git -C "$ws" rev-parse 'HEAD^{tree}' >"$ws/.git/quick-ok"
push_try "$ws"
pass_if "quick: a noted tree passes" equals "$rc" 0
stage "$ws" red.txt 'red on purpose'
commit_try "$ws"
runner=(env AP_NO_QUICK=1 git)
push_try "$ws"
pass_if "quick: a head red on purpose passes when it says so" equals "$rc" 0
stage "$ws" secret.txt 'Zelda Quillfeather'
git -C "$ws" commit -q --no-verify -m probe
git -C "$ws" rev-parse 'HEAD^{tree}' >>"$ws/.git/quick-ok"
push_try "$ws"
runner=(git)
pass_if "quick: neither the note nor the word opens the guard" equals "$rc" 1
pass_if "quick: the guard speaks" out_has '^private_term_pushed@secret.txt'

# The wrap runs from beside the hook, and its absence changes nothing. In GitHub Actions the program takes its base from
# the run's merge commit, which this scratch repository has none of.
unset GITHUB_ACTIONS
new_push_pair
mkdir -p "$ws/ci" "$ws/specs"
stage "$ws" ci/check-spec-trace.py 'def wrap_line(line):'
stage "$ws" specs/a.md "$long"
commit_try "$ws"
pass_if "wrap: without the program the commit passes as it is" equals "$rc:$(git -C "$ws" show HEAD:specs/a.md)" "0:$long"
cp "$repo_root/../ci/check-spec-trace.py" "$scratch/lib/hooks/"
for how in staged all; do
  printf '%s\n' "$long" "- R2: $how ${long#- R1: }" >"$ws/specs/a.md"
  rc=0
  if [[ $how == staged ]]; then git -C "$ws" add specs/a.md; commit_try "$ws"
  else git -C "$ws" commit -qam probe >"$scratch/out" 2>&1 || rc=$?; fi
  pass_if "wrap: commit ($how) passes and says so" equals "$rc:$(cat "$scratch/out")" "0:wrapped@specs/a.md"
  pass_if "wrap: commit ($how) holds the wrapped lines" equals "$(git -C "$ws" show HEAD:specs/a.md | tail -n 1)" "  Second."
  pass_if "wrap: commit ($how) leaves a clean worktree" equals "$(git -C "$ws" status --porcelain)" ""
done
printf '%s\n' "$long Zelda Quillfeather" >"$ws/specs/a.md"
git -C "$ws" add specs/a.md
commit_try "$ws"
pass_if "wrap: the guard refuses first" equals "$rc" 1
pass_if "wrap: a refused commit is not touched" equals "$(git -C "$ws" show :specs/a.md)" "$long Zelda Quillfeather"
rm "$scratch/lib/hooks/check-spec-trace.py"

if (( failures > 0 )); then
  printf 'test-git-config: %d of %d checks failed\n' "$failures" "$checks" >&2
  exit 1
fi
printf 'test-git-config: %d checks ok\n' "$checks"
