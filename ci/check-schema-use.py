#!/usr/bin/env python3
"""The work schema declares only what is used.

Usage: python3 -I -B ci/check-schema-use.py [<repository root>]

For every action type and every view of ontology/work.schema.json it looks for the name as a whole word (an
underscore is part of a word), or for an action also its generated type name (the name in CamelCase, as
`ont schema gen` makes it for crates/ap/build.rs), in the files under crates/ap/src, content, deploy and scripts
and in ontology/migrate. It prints one line `unused action <name>` or `unused view <name>` for each name not
found, in the order of the schema. It takes no list of exceptions: an action a Lead applies by hand is named in
content/runtime-references/ONTOLOGY-USE.md, which is under content.

It also reads every `ap fn <name>` (a name of the form of specs/ap/door.md R8) in the frames of the stages,
crates/ap/src/unit/frames/*.md, and in every file under content, and prints one line
`ungranted_fn <path>:<line> <name>` for each name that no grant of a stage role (implementer, fixer, verifier,
reviewer, writer) in the schema holds, in the order of the paths and lines: a frame or a content file maps to no one
role, so the union of the stage grants decides. It exits 1 when it printed a line, else 0.
"""
import json
import os
import re
import sys

PLACES = ('crates/ap/src', 'content', 'deploy', 'scripts', 'ontology/migrate')
SCHEMA = 'ontology/work.schema.json'
FRAMES = 'crates/ap/src/unit/frames'
STAGE_ROLES = ('implementer', 'fixer', 'verifier', 'reviewer', 'writer')
FN_CALL = re.compile(r'(?<![\w-])ap fn ([a-z][a-z0-9_]{0,63})(?![\w-])')


def type_name(action):
    """The generated type name of an action: each part between underscores with its first letter in upper case."""
    return ''.join(part[:1].upper() + part[1:] for part in action.split('_'))


def texts(root):
    """The text of every file of the places, read as UTF-8 with undecodable bytes replaced."""
    for place in PLACES:
        path = os.path.join(root, place)
        if os.path.isfile(path):
            files = [path]
        else:
            files = [os.path.join(d, name) for d, _, names in sorted(os.walk(path)) for name in sorted(names)]
        for file in files:
            if os.path.isfile(file) and not os.path.islink(file):
                with open(file, 'rb') as handle:
                    yield handle.read().decode('utf-8', 'replace')


def schema_of(root):
    with open(os.path.join(root, SCHEMA), encoding='utf-8') as handle:
        return json.load(handle)


def unused(root, schema):
    words = set()
    for text in texts(root):
        words.update(re.findall(r'\w+', text))
    lines = []
    for action in schema.get('action_types', {}):
        if action not in words and type_name(action) not in words:
            lines.append('unused action ' + action)
    for view in schema.get('views', {}):
        if view not in words:
            lines.append('unused view ' + view)
    return lines


def read(file):
    with open(file, 'rb') as handle:
        return handle.read().decode('utf-8', 'replace')


def stage_texts(root):
    """(path relative to root, text) of each frame of a stage and each file under content, in path order."""
    frames = os.path.join(root, FRAMES)
    if os.path.isdir(frames):
        for name in sorted(os.listdir(frames)):
            file = os.path.join(frames, name)
            if name.endswith('.md') and os.path.isfile(file) and not os.path.islink(file):
                yield FRAMES + '/' + name, read(file)
    content = os.path.join(root, 'content')
    for d, dirs, names in os.walk(content):
        dirs.sort()
        for name in sorted(names):
            file = os.path.join(d, name)
            if os.path.isfile(file) and not os.path.islink(file):
                yield os.path.relpath(file, root).replace(os.sep, '/'), read(file)


def ungranted(root, schema):
    granted = set()
    for grant in schema.get('grants', []):
        if grant.get('role') in STAGE_ROLES:
            granted.update(grant.get('functions', []))
    lines = []
    for path, text in stage_texts(root):
        for number, line in enumerate(text.split('\n'), 1):
            for name in FN_CALL.findall(line):
                if name not in granted:
                    lines.append('ungranted_fn %s:%d %s' % (path, number, name))
    return lines


def main(argv):
    if len(argv) > 2:
        print('usage: ci/check-schema-use.py [<repository root>]', file=sys.stderr)
        return 2
    root = argv[1] if len(argv) == 2 else os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    schema = schema_of(root)
    lines = unused(root, schema) + ungranted(root, schema)
    for line in lines:
        print(line)
    return 1 if lines else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv))
