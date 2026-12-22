#!/usr/bin/env python3
"""host/bootstrap-worker.sh: its pins, its refusals and its read-only mode on a made-up machine.

No test runs install beyond its first refusal. verify reads system files under AP_ROOT and finds the
system's programs through stand-ins on PATH. The functions of install that are tested are called
alone, from a copy of the script without its last line.
"""
import json
import os
import re
import subprocess
import tempfile
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
SCRIPT = REPO / "host" / "bootstrap-worker.sh"
TEXT = SCRIPT.read_text(encoding="utf-8")


def pin(name):
    return re.search(rf"^{name}=(\S+)$", TEXT, re.M).group(1)


STUBS = {
    "id": 'case "$*" in -un) echo "${FAKE_USER:-apcheck}" ;; -u) echo 1000 ;; "-u apcheck") echo 1000 ;; "-nG apcheck") echo "${FAKE_GROUPS:-apcheck users}" ;; esac',
    "getent": 'echo "apcheck:x:1000:1000::$AP_ROOT/home/apcheck:/bin/bash"; [ -n "${2:-}" ] || echo "person:x:1001:1001::$AP_ROOT/home/person:/bin/bash"',
    "passwd": 'echo "apcheck ${FAKE_PASSWORD:-L} 2000-01-01 0 99999 7 -1"',
    "sudo": "exit 1",
    "dpkg-query": 'for p; do :; done; [ "$p" = "${FAKE_MISSING:-}" ] || printf installed',
    "bwrap": "echo 0",
    "gcc": "exit 0",
    "flock": "exit 0",
    "setsid": "exit 0",
    "sha256sum": f'[ "$(cat "$1")" = bun ] && echo "{pin("bun_sha256")}  $1"',
    "tailscale": 'case $1 in status) echo \'{"BackendState":"Running","Self":{"Tags":["tag:ap-checks"]}}\' ;; debug) echo \'"RunSSH": true,\' ;; esac',
    "ps": 'echo "/usr/sbin/tailscaled --state=x --port=41642 --tun=userspace-networking"',
}


class Machine:
    def __init__(self, root):
        self.root = Path(root)
        self.bin = self.root / "stubs"
        self.home = self.root / "home" / "apcheck"
        for name, body in STUBS.items():
            self.stub(self.bin / name, body)
        for name in ("cargo", "rustc"):
            self.stub(self.home / ".cargo/bin" / name, "exit 0")
        rust = pin("rust")
        parts = " ".join(f"{c}-x86_64" for c in ("cargo", "clippy", "rustc", "rustfmt"))
        self.stub(self.home / ".cargo/bin/rustup",
                  f'case $1 in default) echo "{rust}-x86_64 (default)" ;; component) printf "%s\\n" {parts} ;; esac')
        self.put("home/apcheck/.profile", 'PATH="$HOME/.cargo/bin:$PATH"\n')
        self.put("etc/os-release", 'ID=ubuntu\nVERSION_ID="24.04"\n')
        self.put("etc/resolv.conf", "nameserver 192.0.2.1\n")
        self.put("usr/local/bin/bun", "bun")
        self.put("proc/version", "Linux version 0 (native)\n")
        self.put("proc/mounts", "/dev/sda1 / ext4 rw 0 0\n")

    def put(self, path, text):
        target = self.root / path
        target.parent.mkdir(parents=True, exist_ok=True)
        target.write_text(text, encoding="utf-8")

    def stub(self, path, body):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(f"#!/bin/sh\n{body}\n", encoding="utf-8")
        path.chmod(0o755)

    def run(self, *words, **env):
        # The script comes on standard input, as through `tailscale ssh ... sh -s`.
        return self.shell(TEXT, *words, **env)

    def call(self, commands, **env):
        functions, last = TEXT.rsplit("\n", 2)[0], TEXT.rsplit("\n", 2)[1]
        assert last.startswith("main "), last
        return self.shell(f"{functions}\nroot=$AP_ROOT\n{commands}\n", **env)

    def shell(self, script, *words, **env):
        return subprocess.run(
            ["sh", "-s", *words], input=script, capture_output=True, text=True, timeout=60,
            env={"PATH": f"{self.bin}:/usr/bin:/bin", "AP_ROOT": str(self.root), **env},
        )

    def snapshot(self):
        return {str(p): p.read_bytes() for p in self.root.rglob("*") if p.is_file()}


class BootstrapWorker(unittest.TestCase):
    def setUp(self):
        scratch = tempfile.TemporaryDirectory()
        self.addCleanup(scratch.cleanup)
        self.machine = Machine(scratch.name)

    def found(self, **env):
        run = self.machine.run("verify", **env)
        report = json.loads(run.stdout)
        self.assertEqual(run.returncode, 1 if report["differences"] else 0, run.stderr)
        # One line for each difference, between the two lines of the frame.
        if report["differences"]:
            self.assertEqual(len(run.stdout.splitlines()), len(report["differences"]) + 2)
        return [(d["check"], d["found"]) for d in report["differences"]]

    def test_pins_are_the_repository_s(self):
        for path in ("rust-toolchain.toml", "engine/rust-toolchain.toml"):
            self.assertIn(f'channel = "{pin("rust")}"', (REPO / path).read_text(encoding="utf-8"))
        tools = (REPO / "host/deployments/pc-stage-account/install-tools.sh").read_text(encoding="utf-8")
        self.assertIn(f'bun {pin("bun")} {pin("bun_sha256")}', tools)

    def test_a_built_machine_has_no_difference_and_is_not_written(self):
        before = self.machine.snapshot()
        self.assertEqual(self.found(), [])
        self.assertEqual(self.machine.snapshot(), before)

    def test_each_difference_is_named(self):
        self.machine.put("etc/os-release", 'ID=ubuntu\nVERSION_ID="22.04"\n')
        self.machine.put("usr/local/bin/bun", "other")
        self.machine.put("home/apcheck/.netrc", "")
        self.machine.put("home/apcheck/.config/gh/hosts.yml", "")
        self.machine.put("home/apcheck/work/tree/fixture.pem", "")
        found = self.found(FAKE_MISSING="bubblewrap", FAKE_GROUPS="apcheck sudo", FAKE_PASSWORD="P")
        self.assertEqual(
            sorted(c for c, _ in found),
            ["account-group", "account-password", "bun", "credential", "credential", "os", "package"],
        )
        self.assertEqual([f for c, f in found if c == "credential"], ["~/.config/gh/hosts.yml", "~/.netrc"])

    def test_wsl_properties_are_read(self):
        self.machine.put("proc/version", "Linux version 0-microsoft-standard-WSL2\n")
        self.machine.put("etc/wsl.conf", "[boot]\nsystemd=true\n[automount]\nenabled=false\nmountFsTab=false\n"
                         "[interop]\nenabled=false\nappendWindowsPath=false\n[user]\ndefault=apcheck\n")
        self.assertEqual(self.found(), [])
        self.machine.put("etc/wsl.conf", "[boot]\nsystemd=true\n")
        self.machine.put("proc/mounts", "C: /mnt/c 9p rw,aname=drvfs 0 0\n")
        self.assertEqual(sorted({c for c, _ in self.found()}), ["wsl-mounts", "wsl.conf"])

    def test_install_refuses_an_account_that_is_not_root(self):
        run = self.machine.run("install")
        self.assertEqual(run.returncode, 2)
        self.assertIn("install runs as root", run.stderr)

    def refusal(self, state="NeedsLogin", tags="[]"):
        self.machine.stub(self.machine.bin / "tailscale",
                          f"""echo '{{"BackendState":"{state}","Self":{{"Tags":{tags}}}}}'""")
        run = self.machine.call("refuse_used_machine; echo passed")
        if run.returncode == 0:
            self.assertEqual(run.stdout, "passed\n", run.stderr)
            return None
        self.assertEqual((run.returncode, run.stdout), (2, ""), run.stderr)
        return run.stderr

    def test_install_checks_for_a_machine_in_use_before_it_changes_anything(self):
        body = TEXT[TEXT.index("\ninstall_all() {"):]
        self.assertLess(body.index("refuse_used_machine"), body.index("useradd"))

    def test_a_new_or_built_machine_is_taken(self):
        self.machine.put("home/person/.profile", "")
        self.assertIsNone(self.refusal())
        self.assertIsNone(self.refusal("Running", '["tag:ap-checks"]'))

    def test_a_tailnet_node_without_the_tag_is_refused(self):
        for state, tags in (("Running", "null"), ("Stopped", "[]"), ("Running", '["tag:other"]')):
            self.assertIn("without tag:ap-checks", self.refusal(state, tags))
        self.machine.stub(self.machine.bin / "tailscale", "exit 1")
        self.assertIn("cannot be read", self.machine.call("refuse_used_machine").stderr)

    def test_another_default_user_of_wsl_is_refused(self):
        self.machine.put("proc/version", "Linux version 0-microsoft-standard-WSL2\n")
        self.machine.put("etc/wsl.conf", "[user]\ndefault=person\n")
        self.assertIn("default user person", self.refusal())

    def test_an_account_with_its_own_setup_is_refused(self):
        self.machine.put("home/person/.gitconfig", "")
        self.assertIn("the account person has its own setup (~/.gitconfig)", self.refusal())

    def test_a_replaced_file_is_kept_and_no_copy_is_overwritten(self):
        self.machine.stub(self.machine.bin / "sha256sum", 'exec /usr/bin/sha256sum "$@"')
        self.machine.put("etc/file", "first\n")
        run = self.machine.call(
            'kept=$AP_ROOT/kept; f=$AP_ROOT/etc/file; keep "$f" && echo second >"$f" && keep "$f" && keep "$f"')
        self.assertEqual(run.returncode, 0, run.stderr)
        copies = [p.read_text() for p in (self.machine.root / "kept").rglob("file.*")]
        self.assertEqual(sorted(copies), ["first\n", "second\n"])

    def test_the_settings_of_tailscaled_are_set_also_where_no_line_names_them(self):
        self.machine.put("etc/default/tailscaled", '# PORT="41641"\nOTHER=1\n')
        run = self.machine.call('tailscaled_settings "$AP_ROOT/etc/default/tailscaled"')
        self.assertEqual(run.stdout, "OTHER=1\nPORT=41642\nFLAGS=--tun=userspace-networking\n")

    def test_settings_with_no_other_line_or_no_file_do_not_stop_the_install(self):
        own = "PORT=41642\nFLAGS=--tun=userspace-networking\n"
        self.machine.put("etc/default/tailscaled", own)
        for name in ("tailscaled", "absent"):
            run = self.machine.call(f'set -e; tailscaled_settings "$AP_ROOT/etc/default/{name}"; echo end')
            self.assertEqual((run.returncode, run.stdout), (0, own + "end\n"), run.stderr)

    def test_rustup_init_is_pinned_in_the_script(self):
        self.assertRegex(pin("rustup_init_sha256"), r"^[0-9a-f]{64}$")
        self.assertIn("rustup/archive/$rustup_init/", TEXT)
        self.assertNotIn("$url.sha256", TEXT)

    def test_an_unknown_mode_is_refused(self):
        self.assertEqual(self.machine.run("remove").returncode, 2)


if __name__ == "__main__":
    unittest.main()
