# The shared instructions of this host

`content/` is the source of `/root/.agents/`, which every coding CLI on the host loads; `ap deliver` installs it after a merge. Edit it here, write `SHA256SUMS` again and run `python3 -I -B ci/check-content.py`. What must always hold is in `specs/content/agents-file.md`. This file is not installed.
