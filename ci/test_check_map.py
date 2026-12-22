import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("check-map.py")


def run(root):
    return subprocess.run(
        [sys.executable, "-I", "-B", str(SCRIPT)],
        cwd=str(root),
        capture_output=True,
        text=True,
    )


class CheckMapTest(unittest.TestCase):
    def make(self, components=None, files=None):
        tmp = tempfile.TemporaryDirectory()
        root = Path(tmp.name)
        files = files if files is not None else {"a/x.txt": "one\ntwo\nthree\n", "a/y.txt": "hi\n", "b/z.txt": "zz\n"}
        for rel, content in files.items():
            p = root / rel
            p.parent.mkdir(parents=True, exist_ok=True)
            p.write_text(content)
        if components is None:
            components = [{
                "name": "alpha",
                "purpose": "Alpha component.",
                "paths": ["a/"],
                "entry": ["a/x.txt"],
                "spec": [],
                "tests": [],
            }]
        (root / "map.json").write_text(json.dumps({"components": components}))
        subprocess.run(["git", "init", "-q"], cwd=str(root), check=True)
        subprocess.run(["git", "add", "-A"], cwd=str(root), check=True)
        self.addCleanup(tmp.cleanup)
        return root

    def test_valid_directory_component_passes_and_unmapped_files_are_not_policed(self):
        root = self.make()
        r = run(root)
        self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
        self.assertEqual(r.stdout, "")

    def test_map_unreadable(self):
        root = self.make()
        (root / "map.json").write_text("{not json")
        subprocess.run(["git", "add", "-A"], cwd=str(root), check=True)
        r = run(root)
        self.assertEqual(r.returncode, 1)
        self.assertTrue(r.stdout.startswith("map_unreadable"), r.stdout)

    def test_component_invalid_bad_name(self):
        root = self.make(components=[{
            "name": "Bad_Name", "purpose": "Alpha component.", "paths": ["a/"],
            "entry": [], "spec": [], "tests": [],
        }])
        r = run(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("component_invalid", r.stdout)

    def test_component_invalid_single_file_in_paths(self):
        root = self.make(components=[{
            "name": "alpha", "purpose": "Alpha component.", "paths": ["a/x.txt"],
            "entry": [], "spec": [], "tests": [],
        }])
        r = run(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("component_invalid a/x.txt", r.stdout)

    def test_component_invalid_glob_path(self):
        root = self.make(components=[{
            "name": "alpha", "purpose": "Alpha component.", "paths": ["a/*/"],
            "entry": [], "spec": [], "tests": [],
        }])
        r = run(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("component_invalid", r.stdout)

    def test_name_repeated(self):
        comp = {
            "name": "alpha", "purpose": "Alpha component.", "paths": ["a/"],
            "entry": [], "spec": [], "tests": [],
        }
        root = self.make(components=[comp, dict(comp)])
        r = run(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("name_repeated alpha", r.stdout)

    def test_path_missing(self):
        root = self.make(components=[{
            "name": "alpha", "purpose": "Alpha component.", "paths": ["a/", "missing/"],
            "entry": ["a/missing.txt"], "spec": [], "tests": [],
        }])
        r = run(root)
        self.assertEqual(r.returncode, 1)
        self.assertIn("path_missing missing/", r.stdout)
        self.assertIn("path_missing a/missing.txt", r.stdout)


if __name__ == "__main__":
    unittest.main()
