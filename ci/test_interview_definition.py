"""The built files of ontology/contract/question.ts are what it gives: a built file, or the definition, that changed alone fails here
without bun, by the digests of ontology/contract/built.json. Where bun is, the build itself is asked too.
Run: python3 -I -B -m unittest discover -s ci -p 'test_interview_definition.py'
"""
import hashlib
import json
import re
import shutil
import subprocess
import tempfile
import unittest
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BUILT = "ontology/contract/built.json"
SCHEMA = "ontology/work.schema.json"
README = "ontology/README.md"
TABLE = "content/skills/interview/assets/fields.json"
DEFINITION = "ontology/contract/question.ts"
BUILD = "ontology/contract/build.ts"
SECTION = re.compile(r"^## Version \d+: fields of an item of an interview round\n.*?(?=^## |\Z)", re.M | re.S)


def found(root, place):
    """The digest of a file, of a part of a JSON file (path#/pointer) or of the built sections of the README, as it is now."""
    path, _, part = place.partition("#")
    text = (root / path).read_text(encoding="utf-8")
    if part == "built":
        text = "".join(SECTION.findall(text))
    elif part:
        value = json.loads(text)
        for name in part.split("/")[1:]:
            value = (value or {}).get(name)
        text = json.dumps(value, sort_keys=True, ensure_ascii=False, separators=(",", ":"))
    return hashlib.sha256(text.encode()).hexdigest()


def changed_alone(root):
    return sorted(place for place, digest in json.loads((root / BUILT).read_text(encoding="utf-8"))["sha256"].items() if found(root, place) != digest)


class Definition(unittest.TestCase):
    def setUp(self):
        self.root = Path(tempfile.mkdtemp(prefix="interview-definition."))
        self.addCleanup(shutil.rmtree, self.root, True)
        for path in (BUILT, SCHEMA, README, TABLE, DEFINITION, BUILD):
            (self.root / path).parent.mkdir(parents=True, exist_ok=True)
            shutil.copy(ROOT / path, self.root / path)

    def put(self, path, old, new):
        text = (self.root / path).read_text(encoding="utf-8")
        self.assertIn(old, text)
        (self.root / path).write_text(text.replace(old, new, 1), encoding="utf-8")

    # spec: specs/ap/interview.md#R2
    def test_every_built_file_is_what_the_definition_gives(self):
        self.assertEqual(changed_alone(ROOT), [], "run bun ontology/contract/build.ts and commit what it wrote")

    # spec: specs/ap/interview.md#R2
    def test_each_place_that_changes_alone_is_named(self):
        cases = [(DEFINITION, "What hangs on the answer.", "What hangs on it.", DEFINITION), (BUILD, "state_not_settled", "state_odd", BUILD),
                 (TABLE, "왜 묻나", "왜", TABLE), (SCHEMA, '"differs": {', '"differ": {', SCHEMA + "#/object_types/question"),
                 (SCHEMA, '"replaced"', '"replace"', SCHEMA + "#/value_types/question_state"), (SCHEMA, '"answer_not_his"', '"answer_his"', SCHEMA + "#/action_types/settle_question")]
        for path, old, new, place in cases:
            with self.subTest(place):
                before = (self.root / path).read_text(encoding="utf-8")
                self.put(path, old, new)
                self.assertIn(place, changed_alone(self.root))
                (self.root / path).write_text(before, encoding="utf-8")
        self.assertEqual(changed_alone(self.root), [])
        with open(self.root / README, "a", encoding="utf-8") as readme:
            readme.write("\n## Version 99: fields of an item of an interview round\n\nby hand\n")
        self.assertEqual(changed_alone(self.root), [README + "#built"])

    # spec: specs/ap/interview.md#R3
    def test_the_head_of_the_definition_is_the_whole_guide_and_short(self):
        head = (ROOT / DEFINITION).read_text(encoding="utf-8").split("*/", 1)[0]
        self.assertTrue(head.startswith("/**"))
        self.assertLessEqual(len(head.splitlines()), 40)
        for path in (SCHEMA, TABLE, README, BUILT):
            self.assertIn(path, head)

    # spec: specs/ap/interview.md#R4
    def test_every_text_of_a_round_is_restricted(self):
        properties = json.loads((ROOT / SCHEMA).read_text(encoding="utf-8"))["object_types"]["question"]["properties"]
        for name in ("text", "answer", "default_answer", "seen", "options", "choice", "reason", "reading", "read_by", "given", "differs", "asked", "said_by"):
            self.assertIs(properties[name].get("restricted"), True, name)

    # spec: specs/ap/interview.md#R1
    # spec: specs/ap/interview.md#R4
    @unittest.skipUnless(shutil.which("bun"), "bun is not installed here; the digests above hold without it")
    def test_one_row_and_one_build_add_a_field_everywhere_and_take_it_out(self):
        def build(*words):
            return subprocess.run(["bun", str(self.root / BUILD), *words], capture_output=True, text=True, timeout=60)
        self.assertEqual(build("--check").returncode, 0, build("--check").stderr)
        before = {path: (self.root / path).read_text(encoding="utf-8") for path in (BUILT, SCHEMA, README, TABLE, DEFINITION)}
        version = json.loads(before[SCHEMA])["version"]
        row = f"""  {{ on: ["question"], name: "price", property: "price", type: "string", max: 300, restricted: true, label: "드는 것", fill: "round",
    example: "what it costs him", description: "What it costs him.", since: {version + 1} }},
"""
        self.put(DEFINITION, "  // Marks of the round file", row + "  // Marks of the round file")
        self.assertIn(f"not_built@{SCHEMA}", build("--check").stderr)
        self.assertEqual(changed_alone(self.root), [DEFINITION])
        self.assertEqual(build().returncode, 0)
        self.assertEqual((changed_alone(self.root), build("--check").returncode), ([], 0))
        schema = json.loads((self.root / SCHEMA).read_text(encoding="utf-8"))
        self.assertEqual(schema["version"], version + 1)
        self.assertIn("price", schema["object_types"]["question"]["properties"])
        for action in ("settle_question", "settle_question_again"):
            self.assertIn("price", schema["action_types"][action]["parameters"])
            self.assertEqual(schema["action_types"][action]["rules"][0]["set"]["price"], "$price")
        self.assertIn(f"carries nothing for the pair `{version} {version + 1}`", (self.root / README).read_text(encoding="utf-8"))
        self.assertIn('"label": "드는 것"', (self.root / TABLE).read_text(encoding="utf-8"))
        (self.root / DEFINITION).write_text(before[DEFINITION], encoding="utf-8")
        self.assertEqual(build().returncode, 0)
        self.assertEqual({path: (self.root / path).read_text(encoding="utf-8") for path in before}, before)
        self.put(DEFINITION, "restricted: true, label: null, fill: \"answer\"", "label: null, fill: \"answer\"")
        self.assertIn("restricted_unsaid@choice", build().stderr)


if __name__ == "__main__":
    unittest.main()
