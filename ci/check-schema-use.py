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
role, so the union of the stage grants decides.

It then reads the consumers of the schema: the frames of the stages (as above), then every file under content, evals
and specs, each tree in sorted path order (links skipped). A name has the form `[a-z][a-z0-9_]{0,63}` and counts only
in one of these forms, never as a bare word:
- `ap fn <name>` or `ont fn <name>`: kind function.
- A JSON member "action_type" or "object_type" whose value is a string literal of the name form: kind action or
  object_type. A key without quotes (Python `object_type="x"`) does not count, and the JSON member "type" is not
  read: it holds the type of a property, a parameter or an API object, never an object type.
- Only in a file under specs: a backticked name, or a list of them joined by `, `, `, and `, `, or `, ` and ` or
  ` or `, right after `action`, `function`, `type`, `action type` or `object type` (each plural or not, its first
  letter a capital or not), or a backticked name right before ` action`, ` function`, ` type` or ` object type`
  (each plural or not). `action type` is kind action, `type` and `object type` kind object_type; `value type`,
  `link type` and `interface type` are not read, nor `value`, `link`, `interface`, `object` or `action` before
  `action` or `function`.
A kind is checked against the keys of the schema's action_types, object_types or functions, and not at all when the
schema has no such member. For each use whose name the schema lacks it prints one line
`missing <kind> <path>:<line> <name>`, once for a kind, path, line and name, in the order of the places, the lines and
the column of the name, unless ci/schema-use-allow.txt lists the kind and the name or the line is in the text of a
draft rule of a Markdown specification under specs/ (matching `rules_of` of ci/check-spec-trace.py: the
`- R<n> [draft]:` item with its continuation lines, up to the next `- ` item or `#` heading or to a line that is not
indented after an empty one). Such a use still counts as used for `stale_allow`.

ci/schema-use-allow.txt, read when it exists, keeps the names that a file still uses for a part that left: an empty
line or one beginning `#` is skipped, any other line is `<kind> <name> <reason>` (split on the first two spaces, a
kind above, a name of the form, a reason not empty). A malformed line, or a second line of the same kind and name,
prints `bad_allow ci/schema-use-allow.txt:<line>`. A valid line whose name the schema holds in that kind, or whose
kind and name no use above holds, prints `stale_allow <kind> <name>`, in the order of the file.

The lines come in this order: unused, ungranted_fn, missing, bad_allow, stale_allow. It exits 1 when it printed a
line, else 0.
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


CONSUMERS = ('content', 'evals', 'specs')
ALLOW = 'ci/schema-use-allow.txt'
KINDS = {'action': 'action_types', 'object_type': 'object_types', 'function': 'functions'}
NAME = re.compile(r'[a-z][a-z0-9_]{0,63}\Z')
FN_FORM = re.compile(r'(?<![\w-])(?:ap|ont) fn ([a-z][a-z0-9_]{0,63})(?![\w-])')
JSON_FORM = re.compile(r'"(action_type|object_type)"\s*:\s*"([^"\\]*)"')
TICKED = r'`[a-z][a-z0-9_]{0,63}`'
SPEC_AFTER = re.compile(
    r'(?<![\w-])(?:([Vv]alue|[Ll]ink|[Ii]nterface|[Oo]bject|[Aa]ction) )?([Aa]ctions?|[Ff]unctions?|[Tt]ypes?) '
    r'(' + TICKED + r'(?:(?:, (?:and |or )?| and | or )' + TICKED + r')*)')
SPEC_BEFORE = re.compile(r'`([a-z][a-z0-9_]{0,63})` (actions?|functions?|types?|object types?)(?![\w-])')
TICKED_NAME = re.compile(r'`([a-z][a-z0-9_]{0,63})`')
RULE_RE = re.compile(r'^- R([0-9]+)( \[draft\])?:(.*)$')


def draft_lines(text):
    """The 1-based line numbers in the text of a draft rule, matching rules_of of ci/check-spec-trace.py."""
    drafts = set()
    in_rule = False
    is_draft = False
    blank = False
    for number, line in enumerate(text.split('\n'), 1):
        m = RULE_RE.match(line)
        if m:
            in_rule = True
            is_draft = bool(m.group(2))
        elif not in_rule:
            continue
        elif not line.strip():
            blank = True
            continue
        elif line.startswith(('- ', '#')) or (blank and not line[0].isspace()):
            in_rule = False
            is_draft = False
        blank = False
        if is_draft:
            drafts.add(number)
    return drafts


def consumer_texts(root):
    """(path relative to root, text) of each frame of a stage, then of each file under content, evals and specs."""
    for path, text in stage_texts(root):
        if path.startswith(FRAMES + '/'):
            yield path, text
    for place in CONSUMERS:
        for d, dirs, names in os.walk(os.path.join(root, place)):
            dirs.sort()
            for name in sorted(names):
                file = os.path.join(d, name)
                if os.path.isfile(file) and not os.path.islink(file):
                    yield os.path.relpath(file, root).replace(os.sep, '/'), read(file)


def spec_kind(before, word):
    """The kind a word of a specification names, or None: `action type` an action, `object type` or `type` an object
    type; value, link and interface types and any of these words before action or function are not read."""
    word = word.lower().rstrip('s')
    before = before.lower() if before else None
    if word == 'type':
        return {None: 'object_type', 'object': 'object_type', 'action': 'action'}.get(before)
    return word if before is None else None


def uses_of_line(line, in_specs):
    """The uses (column, kind, name) of one line, in the order of their columns."""
    found = [(m.start(1), 'function', m.group(1)) for m in FN_FORM.finditer(line)]
    for m in JSON_FORM.finditer(line):
        if NAME.match(m.group(2)):
            found.append((m.start(2), 'action' if m.group(1) == 'action_type' else 'object_type', m.group(2)))
    if in_specs:
        for m in SPEC_AFTER.finditer(line):
            kind = spec_kind(m.group(1), m.group(2))
            if kind:
                found.extend((m.start(3) + n.start(1), kind, n.group(1)) for n in TICKED_NAME.finditer(m.group(3)))
        for m in SPEC_BEFORE.finditer(line):
            word = m.group(2)
            kind = 'object_type' if word.startswith('object') else spec_kind(None, word)
            found.append((m.start(1), kind, m.group(1)))
    return sorted(found)


def uses(root):
    """Every use (kind, path, line, name, draft) once, in the order of the places, the lines and the columns."""
    for path, text in consumer_texts(root):
        in_specs = path.startswith('specs/')
        drafts = draft_lines(text) if in_specs and path.endswith('.md') else set()
        for number, line in enumerate(text.split('\n'), 1):
            seen = set()
            draft = number in drafts
            for _, kind, name in uses_of_line(line, in_specs):
                if (kind, name) not in seen:
                    seen.add((kind, name))
                    yield kind, path, number, name, draft


def allowed(root):
    """The valid entries of the allow file as (line, kind, name) in its order, and its bad_allow lines."""
    file = os.path.join(root, ALLOW)
    if not os.path.isfile(file):
        return [], []
    entries, bad, keys = [], [], set()
    for number, line in enumerate(read(file).split('\n'), 1):
        line = line.rstrip('\r')
        if not line.strip() or line.startswith('#'):
            continue
        parts = line.split(' ', 2)
        if (len(parts) < 3 or parts[0] not in KINDS or not NAME.match(parts[1]) or not parts[2].strip()
                or (parts[0], parts[1]) in keys):
            bad.append('bad_allow %s:%d' % (ALLOW, number))
            continue
        keys.add((parts[0], parts[1]))
        entries.append((number, parts[0], parts[1]))
    return entries, bad


def missing(root, schema):
    """The missing, bad_allow and stale_allow lines."""
    entries, bad = allowed(root)
    kept = {(kind, name) for _, kind, name in entries}
    held = {kind: set(schema[member]) for kind, member in KINDS.items() if isinstance(schema.get(member), dict)}
    used, lines = set(), []
    for kind, path, number, name, draft in uses(root):
        used.add((kind, name))
        if not draft and kind in held and name not in held[kind] and (kind, name) not in kept:
            lines.append('missing %s %s:%d %s' % (kind, path, number, name))
    stale = ['stale_allow %s %s' % (kind, name) for _, kind, name in entries
             if name in held.get(kind, ()) or (kind, name) not in used]
    return lines + bad + stale


def main(argv):
    if len(argv) > 2:
        print('usage: ci/check-schema-use.py [<repository root>]', file=sys.stderr)
        return 2
    root = argv[1] if len(argv) == 2 else os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
    schema = schema_of(root)
    lines = unused(root, schema) + ungranted(root, schema) + missing(root, schema)
    for line in lines:
        print(line)
    return 1 if lines else 0


if __name__ == '__main__':
    sys.exit(main(sys.argv))
