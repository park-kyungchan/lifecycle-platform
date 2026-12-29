"""Tests of host/deployments/line-gateway/narrow.conf, its README, and its inventory row.

Run: python3 -I -B -m unittest discover -s ci -p test_line_gateway_narrow.py
"""
import hashlib
import json
import unittest
from pathlib import Path

REPO = Path(__file__).resolve().parent.parent
DROPIN = REPO / "host" / "deployments" / "line-gateway" / "narrow.conf"
README = REPO / "host" / "deployments" / "line-gateway" / "README.md"
INVENTORY = REPO / "host" / "deployments" / "host-artifacts.json"
HOST_SOURCE = "/etc/systemd/system/line-gateway.service.d/narrow.conf"
INVENTORY_DEST = "deployments/line-gateway/narrow.conf"


def parse_dropin(path: Path) -> dict[str, list[tuple[str, str]]]:
    """Parse a systemd drop-in file into section -> [(key, value)] pairs."""
    sections: dict[str, list[tuple[str, str]]] = {}
    current = ""
    for raw in path.read_text(encoding="utf-8").splitlines():
        line = raw.strip()
        if not line or line.startswith(("#", ";")):
            continue
        if line.startswith("[") and line.endswith("]"):
            current = line[1:-1].strip()
            sections.setdefault(current, [])
            continue
        if "=" not in line:
            raise AssertionError(f"malformed directive line: {raw!r}")
        key, value = line.split("=", 1)
        sections.setdefault(current, []).append((key.strip(), value.strip()))
    return sections


def values_for(entries: list[tuple[str, str]], key: str) -> list[str]:
    """Return every value assigned to key in order."""
    return [v for k, v in entries if k == key]


def tokens_for(entries: list[tuple[str, str]], key: str) -> set[str]:
    """Return all whitespace-separated tokens across every assignment to key."""
    tokens: set[str] = set()
    for value in values_for(entries, key):
        tokens.update(value.split())
    return tokens


class LineGatewayNarrowTest(unittest.TestCase):
    def test_dropin_sections_and_filesystem_isolation(self):
        sections = parse_dropin(DROPIN)
        self.assertEqual(list(sections.keys()), ["Service"])
        svc = sections["Service"]
        self.assertEqual(values_for(svc, "ProtectHome"), ["tmpfs"])
        self.assertEqual(values_for(svc, "PrivateTmp"), ["yes"])
        self.assertEqual(values_for(svc, "PrivateDevices"), ["yes"])
        self.assertEqual(values_for(svc, "ProtectKernelTunables"), ["yes"])
        self.assertEqual(values_for(svc, "ProtectKernelModules"), ["yes"])
        self.assertEqual(values_for(svc, "ProtectKernelLogs"), ["yes"])
        self.assertEqual(values_for(svc, "ProtectControlGroups"), ["yes"])
        self.assertEqual(values_for(svc, "ProtectProc"), ["ptraceable"])
        self.assertEqual(values_for(svc, "PrivateUsers"), ["yes"])
        self.assertEqual(
            tokens_for(svc, "TemporaryFileSystem"),
            {"/run:ro", "/var/lib:ro", "/dev/shm:mode=1777"},
        )
        self.assertEqual(
            tokens_for(svc, "BindReadOnlyPaths"),
            {
                "/root/workspace/tools/line-gateway",
                "/run/systemd/resolve/stub-resolv.conf",
            },
        )
        # Never bind /run/systemd as a whole (which would expose /run/systemd/private).
        bound = tokens_for(svc, "BindPaths") | tokens_for(svc, "BindReadOnlyPaths")
        self.assertNotIn("/run/systemd", bound)
        self.assertNotIn("/run/systemd/private", bound)

    def test_dropin_hides_host_keys_credentials_and_backups(self):
        svc = parse_dropin(DROPIN)["Service"]
        hidden = tokens_for(svc, "InaccessiblePaths")
        required = {
            "/etc/agent-platform",
            "/etc/ssh",
            "/etc/shadow",
            "-/etc/shadow-",
            "/etc/gshadow",
            "-/etc/gshadow-",
            "-/etc/ssl/private",
            "-/etc/credstore",
            "-/etc/credstore.encrypted",
            "-/etc/education-platform",
            "-/etc/phone-agent",
            "-/etc/host-firewall.d",
            "-/etc/traefik",
            "-/var/backups",
            "-/opt",
        }
        self.assertTrue(required.issubset(hidden), f"missing paths: {sorted(required - hidden)}")

    def test_dropin_clears_capabilities_and_narrows_network(self):
        svc = parse_dropin(DROPIN)["Service"]
        self.assertEqual(values_for(svc, "CapabilityBoundingSet"), [""])
        self.assertEqual(values_for(svc, "AmbientCapabilities"), [""])
        denied = tokens_for(svc, "IPAddressDeny")
        required_denied = {
            "127.0.0.0/8",
            "::1/128",
            "169.254.0.0/16",
            "fe80::/10",
            "100.64.0.0/10",
            "fd7a:115c:a1e0::/48",
            "10.0.0.0/8",
            "172.16.0.0/12",
            "192.168.0.0/16",
        }
        self.assertTrue(
            required_denied.issubset(denied),
            f"missing denied prefixes: {sorted(required_denied - denied)}",
        )
        self.assertEqual(tokens_for(svc, "IPAddressAllow"), {"127.0.0.53/32"})

    def test_inventory_records_dropin_with_matching_digest(self):
        rows = json.loads(INVENTORY.read_text(encoding="utf-8"))
        matches = [r for r in rows if r.get("destination") == INVENTORY_DEST]
        self.assertEqual(len(matches), 1, f"expected one inventory row for {INVENTORY_DEST}")
        row = matches[0]
        self.assertEqual(row["source"], HOST_SOURCE)
        self.assertEqual(row["sha256"], hashlib.sha256(DROPIN.read_bytes()).hexdigest())

    def test_readme_documents_install_readback_and_undo(self):
        text = README.read_text(encoding="utf-8")
        self.assertIn(HOST_SOURCE, text)
        self.assertIn("systemctl daemon-reload", text)
        self.assertIn("systemctl restart line-gateway", text)
        self.assertIn(
            "ls /proc/$(systemctl show -p MainPID --value line-gateway)/root/etc/agent-platform/credentials | wc -l",
            text,
        )
        self.assertIn("/run/systemd/private", text)
        self.assertIn("PrivateDevices=yes", text)
        self.assertIn("ProtectProc=ptraceable", text)
        self.assertIn("PrivateUsers=yes", text)
        self.assertIn("systemd-run", text)
        self.assertIn("/dev/sda1", text)
        self.assertIn("AGENT_HANDLER_CMD", text)
        self.assertIn(f"rm -f {HOST_SOURCE}", text)


if __name__ == "__main__":
    unittest.main()
