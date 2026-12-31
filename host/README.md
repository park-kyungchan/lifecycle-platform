# The host's configuration

`host/` of lifecycle-platform holds the files that configure the host: the source of
the policy file `/etc/agent-platform/policy.json` with the script that installs it,
the recorded copies of host configuration files (the login path and the
public-interface firewall among them) with their inventory, and the system Git
configuration. No program is
built here. Its history is that of the former operations repository, merged in.
The repository's `AGENTS.md`, `REVIEW.md` and `./check` hold for it; this file adds
only the rules of these files.

## Contents

| Path | What it is |
| --- | --- |
| `deployments/host-artifacts.json` | The inventory: for each recorded copy, the host file (`source`), the copy (`destination`, relative to `host/`) and the SHA-256 of the copy's bytes (`sha256`) |
| `deployments/ssh/` | The Tailscale-only sshd drop-in, the plain-ssh drop-in `00-01-ssh-only.conf` and the `ssh.socket` override |
| `deployments/tsidp/` | Retired (`README.md` note only; compose copy removed from `host-artifacts.json`) |
| `deployments/host-cron/` | The Docker prune cron files |
| `deployments/host-firewall/` | The nftables table of the public interface `eth0` and the unit that loads it at boot; its `README.md` maps each file to its host path |
| `deployments/line-gateway/` | The systemd narrowing drop-in `narrow.conf` for `line-gateway.service` and its install, read-back, and undo guide |
| `deployments/api-credit/`, `deployments/pc-account/`, `deployments/pc-stage-account/` | Notes on the API credit's key file and the PC's accounts (`README.md` only) |
| `etc/agent-platform/policy.json` | The source of the host's `/etc/agent-platform/policy.json` (section "The policy file") |
| `scripts/install-etc.sh` | Installs the policy file from a merged commit, checks it against the host, or puts a kept copy back |
| `scripts/test-install-etc.sh` | The tests of `install-etc.sh` |
| `bootstrap-worker.sh` | Builds a check worker (`install`) and reads one back (`verify`); `deployments/pc-account/README.md` says how it is used |
| `programs.json` | The table of programs: what a program is, where it lives, which nightly copy takes it (`specs/ap/archive.md` R67). Its readers run from the checkout of this repository, so nothing installs it |
| `private-copy.json` | The sets of `scripts/ap-private-copy`, and what is left out of every copy, by name and with the reason |
| `git/` | The system Git configuration: the roster checks (`git/hooks/pre-commit`, `git/hooks/pre-push`) and the configuration files (section "Git configuration") |
| `scripts/test-git-config.sh` | The tests of `git/` |

The copies the inventory names are byte copies of the host files:
`deployments/ssh/00-01-ssh-only.conf` and `deployments/host-firewall/` as captured
on 2026-11-22, the others on 2026-11-04. Each directory's `README.md` maps its
files to their host paths.

## Who uses it

`ap deliver` runs `scripts/install-etc.sh` (`check`, then `install` of the tip it
delivered) when the host's request names this repository in its member `etc`
(`specs/ap/deliver.md` R71 to R74, `deploy/README.md` "The configuration files"); the
Lead runs it by hand only for a rollback, a fast-path order or a merge the
installer cannot judge. The watch's detector `drift` compares the inventory's host
files with their digests and the host's `/etc/` with `etc/` of the commit `ap` was
installed from (`specs/ap/watch.md` R27, R29, R34). The Lead installs `git/` by hand
(section "Git configuration"). The
recorded copies under `deployments/` change on the host only by the Lead's hand,
under the procedure below.

## The check

The repository's `./check` runs, without a Rust build, the steps of this tree
(`ci/check-host.py`): every tracked JSON file under `host/` parses, every shell
script passes `bash -n`, every inventory row's copy exists and matches its recorded
SHA-256, and every file under `deployments/` is the inventory, a row's copy or a
`README.md`; then `scripts/test-git-config.sh` and `scripts/test-install-etc.sh` (scratch
directories, fakes of `ont` and `ap`; no network, no root, no host file). The check compares each copy with its
recorded digest, never with the host: a difference between a copy and the host is
found only by reading the host (the watch).

## Changing a record

- Never edit a recorded copy by hand. A copy is refreshed only from the host: copy
  the host file's bytes unchanged, and write the new SHA-256 of those bytes into its
  inventory row in the same commit.
- A new recorded copy gets a row in the inventory; a file under `deployments/`
  without a row fails the check.
- Environment files and their values stay untracked (`host/.gitignore`). Existing
  `${VAR}` references in a copy stay as they are. Never commit a credential, a host
  key, an environment file or private data.

## The policy file

`etc/agent-platform/policy.json` is the host's policy of models and accounts for `ap
run` (and the settings `ap quota` and `ap unit` read from the same file).
The host copy `/etc/agent-platform/policy.json` is installed from a merged commit and
by no other means, but the fast path below. It is the only file under `etc/`.
`deliver.json` is not here: its source is `deploy/deliver.json`, installed as
`deploy/README.md` says. A change of the policy is a pull request that edits the
file, together with the code that reads a new member; the next delivery installs
both.

| Form | What it does |
| --- | --- |
| `install <commit> [--past <commit>:<reason>]...` | Installs the file from `<commit>`, read from the objects of the Git repository of the working directory (no clone, no fetch, no remote), after the accepted check and `ap policy check` on the staged bytes. The accepted check starts at the commit the installer recorded: it must be an ancestor of `<commit>` through any parent (a commit of the former operations repository is, through the merge that imported its history) and not `<commit>` itself (`not_forward`); every commit of the first-parent walk from `<commit>` back to that record, or to the first merge whose first parent does not hold it, must pass `ap deliver accepts --clone <repo> <commit>` (`specs/ap/deliver.md` R75: `second_parent`, or `machine_merge` with a closed `landed` `merge` object of `check_conclusion` `success` in the store) and have a closed accepting review of its head in the store (a carried review on an updated head counts by the pull request of the review it was carried from); without a record `<commit>` alone. When the target already holds the bytes it writes nothing and keeps no copy; else it keeps the previous bytes in `/var/backups/agent-platform-etc/policy.json.before-<UTC stamp>`, replaces the target by rename and reads it back. Either way it records the commit and digest in `/var/lib/agent-platform/etc/installed` |
| `check [<commit>]` | Prints `same` (exit 0) or `differs <target>` (exit 1) against `<commit>`, by default the working directory's `HEAD`; it writes nothing but its lock |
| `rollback <kept file>` | Puts one kept `policy.json.before-<stamp>` back, after `ap policy check`, keeping the current bytes first; it needs no repository |

The script holds the lock `/var/lib/agent-platform/etc/lock` and refuses with a code
on stderr and exit 2 before any write (`busy`, `not_forward`, `not_accepted`,
`tree_differs`, `record_invalid`, `commit_unknown`, `verify_failed`,
`target_changed`, `target_not_regular` and others). `AP_ETC_ROOT` prefixes every host
path for the tests. It writes no other path, never runs `systemctl` and never
touches a login part.

The policy's v3 members: `units.approval` says which unit of class contract merges on its verifier's accept (its head meets no path of `guarded`, and `sample` sets how many accepted merges are drawn for a later look); `work.slots` is how many units the dispatch pass runs at once (6); `routing` holds the tier `order`, the `large_lines` bound, the `map` of implementer and verifier tiers by kind and size, and the `bar` a tier must meet; and `measure.domain_clis` lists domain CLIs and their read/write verbs counted by `ap measure sessions` (`specs/ap/measure.md` R7).
The member `routing.order` lists `["agy","gemini-helium-low"]`, `["agy","gemini-helium-medium"]`, `["agy","gemini-helium-high"]`, `["claude","sonnet"]`, `["agy","gemini-4-neon-low"]`, `["agy","gemini-4-neon-medium"]`, `["agy","gemini-4-neon-high"]`, and `["claude","opus"]` (Hydrogen is no longer in `routing.order`). The order decides: a tier is admitted where its pair stands at or after the row's pair, and `routing.map` sends implementers to `gemini-helium-{medium,high}` and verifiers to `["claude","opus"]`.
A unit whose tier names a runtime outside `routing.order` is refused `tier_not_in_order` until a later policy unit adds it.
Muse left the policy on the user's word of 2026-11-24: its models and its account are no longer in the file.

- `host/` is a protected tree (`units.approval.guarded`): a change under it is a
  change the Lead reads.
- The Lead runs `install-etc.sh check` before a hand install and at each STATE
  checkpoint.
- The fast path: when the user orders a change that must take effect at once, the
  Lead edits the host file by hand, records the user's request in STATE, and opens
  the pull request that makes the source equal within the hour. Until it is merged
  and installed, `install-etc.sh check` prints the difference, and `install` refuses
  `target_changed` for a hand edit that is not yet in the source.

## The login path

The sshd drop-ins (`deployments/ssh/90-tailscale-only.conf` and
`deployments/ssh/00-01-ssh-only.conf`), the `ssh.socket` override
(`deployments/ssh/ssh.socket.d/override.conf`) and `deployments/host-firewall/` are
records of the login path as it is now. Nothing of this tree installs or reloads
them, and no agent runs a script of the login path; the policy file under `etc/` is
the only file a script of this tree installs. A change of the login path is made
only when the user orders it, by the user's procedure and by no timer:

1. the user confirms that the provider's console is the way back in;
2. the new file is written;
3. `sshd -t` passes and `sshd -T` prints the expected setting, both before any
   reload; on a mismatch the previous bytes return and nothing is reloaded;
4. a timed restore of the previous bytes with a reload is armed;
5. the reload;
6. the timed restore is cancelled only after the user reports a new login from a
   device. An agent's session on the host proves nothing about a new login.

## Git configuration

`git/` holds what the Lead installs into `/usr/local/lib/agents-git/` and
`/etc/gitconfig`. Nothing here installs it; the commands below run in `host/`.

| File | What it is |
| --- | --- |
| `git/system.gitconfig` | The lines of `/etc/gitconfig`: the `includeIf "gitdir:…"` lines for the scopes below, and `includeIf "hasconfig:remote.*.url:…"` lines for a clone of a repository under the root rule anywhere |
| `git/clones.gitconfig` | For every repository in these scopes: `core.hooksPath` (the hook directory) and `agents.roster` (a glob of the pupil roster files, `roster*.json`), `agents.publicRoot` (the root rule below), `agents.publicRepository` (every repository that `github/repositories.json` calls public; a test compares the two), no `push.default` (a task branch tracks `origin/main`, and `upstream` would push it to `main`) |
| `git/lessons.gitconfig` | For `work/edu-lessons` only, included last: Git's default hook directory again, because that repository holds the pupils' rows, has no remote, and the check would refuse its every commit |
| `git/hooks/pre-commit` | The commit roster check, the form rule, the check of Rust formatting, then the wrap of changed specifications |
| `git/hooks/pre-push` | The root rule, the push roster check and the form rule, then the question for `./check quick` |
| `git/hooks/private_forms.py` | The forms of keys and personal numbers, spelled here only: both hooks run it from their own directory, `scripts/ap-pupil-texts` and the batch runners load it |

**Scopes.** Every repository below `/root/workspace/work/`, `/root/workspace/archive/`
and `/home/palantirkc/work/`, at any depth and whatever its name (but `edu-lessons`), and
every clone under `/root/workspace/platforms/` and `/home/palantirkc/platforms/`
with its linked worktrees (the patterns end in a slash and carry no `.git`, so
Git matches the main checkout's `.git` and every `.git/worktrees/<n>`). A clone
of the academy is checked like every other since 2026-12-25. Every linked
worktree of a matched clone is matched with it, the worktrees of stages among
them. The configuration is the system file, not `/root/.gitconfig`, so that a
session whose `HOME` is not `/root` reads it too.

A repository's own hook in `.git/hooks` does not run in a matched clone, because
`core.hooksPath` overrides it. These hooks deliberately do not call it:
`pre-commit` runs outside the sandbox for a stage through `ap hook pre-commit`,
so a file a stage puts into `.git/hooks` would run there. The corpus
`/root/workspace/external/reference-docs` stays outside these scopes because it
has a `pre-commit` hook of its own in `.git/hooks`; `scripts/ap-pupil-terms`
counts the corpus every day.

**A repository inside `work/` is a linked worktree of a clone in `platforms/`,
not a full clone.** The open copy leaves `.git` out and bundles unpushed commits
only from three repositories (`specs/ap/archive.md` R67); the private copy takes
the `.git` of `platforms/studio` whole. So commits that exist only in a clone in
an open home are in no copy, and neither are those of `academy-tools` and
`phone-harness-workspace` until they are pushed. The old `academy-platform` is private and takes no new work; its history is in the bundle `academy-platform-history`. A program without a remote keeps its own repository in its home
(`learning/program`, copied with its `.git`).

**The checks** (`git/hooks/pre-commit` and `git/hooks/pre-push`) read the roster
files named by `agents.roster`
(`/var/lib/agent-platform/private/pupil-terms/roster*.json`, holding `roster.json`,
and `roster-studio.json` and `roster-lms.json` when present), each a JSON array
of objects. The terms are the values of `student_name` and `student_id` of at
least 2 characters (a number counts as its decimal text). They refuse with
`roster_unreadable` when the key is absent, the glob names no file, a file is
unreadable or not a JSON array of objects, or an object yields no term (an empty
array passes beside other files, but the files together must yield a term). They
print no term, no line of a diff and no roster content; they make no network
call. Terms are written only to a `0600` temporary file that a `trap` removes,
and reach `grep` only through `-f`.

`pre-commit` refuses with `private_term_staged` when a staged path holds a term
(one line with a count, no path) or an added line holds a term (one line per
path with the count). It reports `staged_unreadable` when Git cannot read the
staged changes. It also refuses with
`not_formatted@<path>: run rustfmt --edition 2024 <path>` when a staged
non-deleted `.rs` file fails `rustfmt --edition 2024 --check` run outside the
worktree on standard input. When `rustfmt` is absent, fails without `Diff in`
output (such as on a parse error), or the first line begins with
`// Generated by `, the file refuses nothing and is counted in one line on
stderr after all refusals:
`format_not_checked: <n> staged .rs files (generated, not parsed, or rustfmt did not run); the hosted check decides`.
A path that holds a roster term is neither checked nor counted.

Last, and only for a commit that passed all of this, `pre-commit` runs the
installed copy of `ci/check-spec-trace.py` beside it with `--wrap-staged`: in a
repository whose own copy has that rule, the changed long lines of the staged
specifications are wrapped in the commit, and in the working file when it is the
staged one (`wrapped@<path>`). It refuses nothing, and without that copy the
commit goes on as it is. It leaves alone a merge, `git commit <path>` and a
stage's commit (`ap hook pre-commit`); `./check quick` wraps there.

`pre-push` checks what a push brings to the remote, so that a name introduced by
`merge`, `rebase`, `cherry-pick`, `am` or `--no-verify` is caught too:
deletions (all-zero local sha) pass; an update of a ref checks the added lines
and paths of the difference from the remote's old commit to the new one and of
every commit in between (merges by the lines that no parent has); an unknown old
commit is checked as a new ref; a new ref checks every commit that no
remote-tracking ref of that remote holds and, when there is a merge-base with a
remote-tracking ref, the difference from it. A clean push runs one stream of Git
and one search over it; single commits and paths are inspected only after a hit.
It refuses with `private_term_pushed@<path>: <n> added lines hold a roster name
or id (<commit>)`, with `private_term_pushed` and a count (no path) when a
path itself holds a term, or without naming the text when a commit message
(subject or body), author or committer name or email, pushed branch or tag name, or
annotated tag name, tagger or message holds a term (metadata is read without `--diff-filter`,
so empty and deletion-only commits are checked too). It refuses with
`commits_unreadable` when Git cannot
read the commits or stdin is malformed. When `AP_DOOR` is set and not empty and
the roster cannot be read, `pre-push` passes and prints one line on stderr that
says the check did not run here; with a readable roster it checks there as
everywhere. For a repository under the root rule, and for each one that
`agents.publicRepository` lists, it refuses there too; an address that holds
`github.com` and such a repository in an unknown form counts as listed.

**The form rule** (`git/hooks/private_forms.py`; both hooks, after the roster
check). An added line that holds one of these forms is refused with
`private_form_staged@<path>` or `private_form_pushed@<path>`, the number of lines
and the name of the form, never the value:

| Form | What passes |
| --- | --- |
| `kr_mobile`: a Korean mobile number, with up to three hyphens, spaces, points or brackets between its parts or none, also with `+82` | `0000` as one of the two parts; both parts one digit repeated or a run (`1234-5678`, `1111-2222`); digits without a separator that touch a letter (but not that of an escape, as in `\n`) or a decimal point |
| `rrn`: a resident registration number, also of a registered foreigner | no such month or day; the last six digits one digit repeated or a run |
| `private_key`, `github_token`, `model_key`, `tailnet_key`, `google_client_secret`, `assigned_value` (32 bytes or more behind a name such as `token` or `password`) | a value that holds `example`, `fake`, `dummy`, `synthetic`, `invented`, `placeholder` or `redacted`; a web token without its signature |
| `web_token`: a web token (`eyJ...`) with its signature, behind `Bearer` or alone | a value that holds one of these words |

Measured 2026-12-31 over the last 200 commits on `origin/main` of each clone of
`platforms/` (952 commits of seven clones): 5 commits would have been refused, all
for a key form in a test; the form of the batch runners, which pass nothing over,
would have refused 43 for a mobile number alone. Only new lines count: a file that
holds a fixture may be changed and renamed, and a branch may take in `main`. So
`pre-push` reads the commits that no remote-tracking ref of that remote holds (a merge by the lines
that no parent has), and `pre-commit` leaves the commit that ends a merge to it.
A path that holds a form or a listed name itself is not shown in a refusal. A
`private_forms.py` that is missing, empty or broken refuses with `forms_unreadable`,
also behind `AP_DOOR`. Not read by this rule: commit messages, tags, file names,
mail addresses, and in a merge a file that holds a NUL byte.

**The quick check** (`pre-push`, after every rule above and only for a push that
they let through; `specs/ap/check.md` R54). A branch whose own `check` has the mode
`quick` is refused with `quick_check_missing` until `./check quick` was green for
the tree of its head. The hook reads the file `quick-ok` in the common Git
directory and runs nothing of the repository. It asks nothing of a deletion, a tag,
a commit that `origin/main` holds, a push behind `AP_DOOR`, or a repository without
that mode; `AP_NO_QUICK=1 git push` sends a head that is red on purpose, with the
guard as strict as ever.

**The root rule** (`pre-push`, before the roster check). The history of the old
private academy repository holds pupils' files and must never reach a public one.
`agents.publicRoot` in `git/clones.gitconfig` lists `<owner>/<repo> <root commit>`.
A push to such a repository passes only when each pushed object has exactly one
root commit, the recorded one. The refusals (exit 1):

| Code | Why |
| --- | --- |
| `public_root_pending` | The recorded value is no full commit id yet; only a deletion passes |
| `foreign_history` | Another root, or more than one (an old branch, a tag on it, a merge of it) |
| `shallow_history` | The clone is shallow, so its roots cannot be seen |
| `commits_unreadable` | An object cannot be read, or is no commit |
| `address_unclear` | The address holds `github.com` and the repository in a form that the hook cannot read |

Replaced and grafted parents do not count. The address is compared without letter
case, login, token, port, `www.`, `.git` and last slash, in the https, `ssh://` and
`git@host:` forms, and whatever the host is called (an SSH alias). A second
`agents.publicRoot` value in a clone cannot loosen the rule: every value must match.
A clone outside the scopes gets the hooks when a remote's `url` names the repository
in the lower-case form; it gets none when it only pushes to a bare address, or names
the repository only in `pushurl`. The root commit of `park-kyungchan/academy-tools` is recorded as `380b1c3b2b48cefe079a876a1a020f8c4d482ec6`.

**Install and undo** (the Lead, after a merge). Check that at least one roster
file matching `/var/lib/agent-platform/private/pupil-terms/roster*.json` (for
example `roster.json`) is present and not empty first: without it every commit
and push in every scope is refused (`roster_unreadable`). `ap-pupil-terms.service`
creates and updates those files.

```bash
test -s /var/lib/agent-platform/private/pupil-terms/roster.json
old=/var/lib/agent-platform/git-config-before-$(date -u +%Y%m%dT%H%M%SZ)
install -d -m 0700 "$old"
cp -a /etc/gitconfig /usr/local/lib/agents-git "$old/"
install -d -m 0755 /usr/local/lib/agents-git/hooks
install -m 0644 git/hooks/private_forms.py /usr/local/lib/agents-git/hooks/   # before the hooks, which refuse without it
install -m 0644 ../ci/check-spec-trace.py /usr/local/lib/agents-git/hooks/   # pre-commit wraps with it; again when its wrap rule changes
install -m 0644 git/clones.gitconfig git/lessons.gitconfig /usr/local/lib/agents-git/
install -m 0755 git/hooks/pre-commit git/hooks/pre-push /usr/local/lib/agents-git/hooks/
install -m 0644 git/system.gitconfig /etc/gitconfig
rm -f /usr/local/lib/agents-git/{alias,work}.gitconfig   # git task-new and its push.default, gone since 2026-12-30
# undo (in a later shell, set old to that dated directory first)
test -d "${old:?}" && rm -f /etc/gitconfig && rm -rf /usr/local/lib/agents-git
[ ! -e "${old:?}/gitconfig" ] || cp -a "${old:?}/gitconfig" /etc/gitconfig
[ ! -d "${old:?}/agents-git" ] || cp -a "${old:?}/agents-git" /usr/local/lib/agents-git
```

The `cp -a /etc/gitconfig /usr/local/lib/agents-git "$old/"` line is skipped on
a new host that has neither (if only one exists, keep that one). The undo puts
back only what was kept in `$old` and fails before removing anything if `old`
is empty or not a directory. Taking all checks off the host is another act
(`rm -f /etc/gitconfig && rm -rf /usr/local/lib/agents-git`, or removing the
lines of `git/system.gitconfig` from a merged `/etc/gitconfig`).

`install` of `/etc/gitconfig` assumes the file is absent; if it exists, merge the
lines of `git/system.gitconfig` into it instead, and the undo puts back the kept
copy from `$old` (or removes those lines). Compare each installed file with
`cmp`. Read the result with
`git config --show-scope --show-origin --get core.hooksPath` in a scope directory.

To update only `pre-push` by hand (and undo it), when `private_forms.py` beside it
is already that of the same commit:

```bash
cp -a /usr/local/lib/agents-git/hooks/pre-push /var/lib/agent-platform/pre-push.before
install -m 0755 git/hooks/pre-push /usr/local/lib/agents-git/hooks/pre-push
# undo:
install -m 0755 /var/lib/agent-platform/pre-push.before /usr/local/lib/agents-git/hooks/pre-push
```

**`--no-verify` is not used by an agent.** If the roster file moves, change the
glob: `git config --system agents.roster '<new glob>'` (read back with
`git config --show-origin --get agents.roster` in a scope directory; undone with
`git config --system --unset agents.roster`). The new value is written at the end
of `/etc/gitconfig`, after the `includeIf` lines, so it wins.

**What the check does not see.** `git push --no-verify` (and
`git commit --no-verify` if the push is also skipped); `-c core.hooksPath=…`;
`-c agents.roster=…`; `GIT_CONFIG_NOSYSTEM`; `ap merge` and `ap deliver` (they
call Git with `-c core.hooksPath=/dev/null`: `ap deliver` pushes nothing, and
`ap merge` pushes the merge of two commits that GitHub holds already, so what a
head pushed from another machine brings lands unread by these hooks); commit messages at commit time
(`pre-commit` does not read them; `pre-push` does); compressed content (a
packed archive, an image); a merge on GitHub (makes no local commit or push);
a push from inside a stage sandbox where `AP_DOOR` is set and the roster cannot
be read (`pre-push` does not run through the door); commits already on the
remote before the push (and, for a new ref, commits already held by a
remote-tracking ref of that remote); a clone placed outside the matched
directories, unless a remote's `url` names a repository under the root rule (above).
A push to an address without a remote name, or to a remote that
was never fetched, checks the whole history.
