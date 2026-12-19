#!/usr/bin/env python3
"""A schema is held against five design anti-patterns.

Usage: python3 -I -B ci/check-schema-design.py [--schema <path>] [--max-debt <n>] [--base-debt <path-or-git-ref>] [<repository root>]

Without `--schema`, it reads ontology/work.schema.json and ci/schema-design-debt.json of the root (the current
directory without an argument) and, only when the debt file holds a waiver, the committer date of HEAD of the root,
read with `git -C <root> log -1 --format=%cI HEAD`, its calendar date as written (never the wall clock). With
`--schema <path>`, it reads that schema (relative to the root when not absolute) with no debt list and no waivers.
With `--max-debt <n>`, it also counts an error when debt exceeds `n`. With `--base-debt <path-or-git-ref>`, it reads
the base debt JSON from a file path or `<git-ref>:ci/schema-design-debt.json` and counts an error for every debt name
absent from the base debt list (ratchet). It writes nothing.

The classes. A name is `<object_type>.<property>` for a property and the type's or action's own name otherwise.
A word is a part of a name between underscores.
- no_description: a property of an object type (not a parameter of an action) whose `description` is missing, not a
  string or empty after trimming.
- string_key: a property of an object type whose type is `string` or a value type whose `base` is `string`, and whose
  name is the name of an object type, or that name followed by `_key` or `_id`. A reference (`{"ref": ...}`, or an
  array of them) is never one.
- unreferenced_type: an object type that no reference property (a property of any object type whose type is
  `{"ref": T}`, or an array of it), no link type (its `from` or `to`), no rule of an action type (the value of
  `create_object`, `modify_object`, `create_or_modify_object`, `delete_object`, `set_reference`, or the
  `object_type` of a `clear_reference`), no view (`object_type`) and no function (a whole-word match in its JSON
  text) names. A whole word is bounded by no letter, digit or underscore.
- single_property_action: an action type with exactly one rule that edits exactly one property of one object: a
  `clear_reference`, a `set_reference`, or a `modify_object` (with or without `target`) whose `set` holds exactly one
  property. A `create_object` or `create_or_modify_object` rule, a second rule and a rule that sets two properties
  make an action no offender.
- vague_name: an object type, a property of an object type or an action type whose whole name, or whose last word,
  is one of data, info, item, thing, misc, stuff, object, record.

The debt file, `ci/schema-design-debt.json`: {"debt": {<class>: [<name>, ...]}, "waivers": [{"class", "name",
"reason", "owner", "until"}]}. Debt holds exactly the offenders of the base's schema. A class without a list holds
none. A name that stands once in a class's list and is an offender is debt; each other offender is waived when a
waiver names its class and name, else it is reported.

Output: one line `<class> <count> debt <n> waived <m>` for each class in the order above (count: offenders of the
class; n: those in debt; m: those not in debt that a waiver names), then `offender <class> <name>` for each offender
that is neither (at most 20 a class, the schema's order), then `error <text>` for each error, then
`schema-design: <total> offenders, <debt> debt, <waived> waived, <errors> errors`.

Errors, each counted: a name twice in a class's debt list (each repeat); a name in debt that is no longer an offender;
a waiver whose class and name is no offender, or is also in debt; a waiver without `reason`, `owner` or `until` (a
non-empty string each); an `until` that is not a date YYYY-MM-DD; more than 5 waivers (once); a waiver whose `until`
is before the committer date of HEAD, or more than 30 days after it.

Exit 1 when an offender is neither debt nor waived or an error was counted, else 0. Exit 2 when the schema or the
debt file cannot be read or is not the stated JSON form (a class that is none of the five, a list that is not of
strings, a waiver that is not an object with string `class` and `name`), or when a waiver exists and the committer
date of HEAD cannot be read.
"""
import datetime
import json
import os
import re
import subprocess
import sys

SCHEMA = 'ontology/work.schema.json'
DEBT = 'ci/schema-design-debt.json'
CLASSES = ('no_description', 'string_key', 'unreferenced_type', 'single_property_action', 'vague_name')
LISTED = 20
MAX_WAIVERS = 5
MAX_DAYS = 30
VAGUE = frozenset(('data', 'info', 'item', 'thing', 'misc', 'stuff', 'object', 'record'))
TYPE_RULES = ('create_object', 'modify_object', 'create_or_modify_object', 'delete_object', 'set_reference')
DATE = re.compile(r'[0-9]{4}-[0-9]{2}-[0-9]{2}\Z')


class Unreadable(Exception):
    pass


def load(root, rel):
    try:
        with open(os.path.join(root, rel), encoding='utf-8') as handle:
            data = json.load(handle)
    except (OSError, ValueError) as error:
        raise Unreadable('cannot read %s: %s' % (rel, type(error).__name__))
    if not isinstance(data, dict):
        raise Unreadable('%s is not a JSON object' % rel)
    return data


def members(value, what):
    """The members of a JSON object, which must be one; an absent member is empty."""
    if value is None:
        return {}
    if not isinstance(value, dict):
        raise Unreadable('%s is not a JSON object' % what)
    return value


def ref_of(kind):
    """The type a property type references, or None: {"ref": T} or {"array": {"ref": T}}."""
    if isinstance(kind, dict):
        if isinstance(kind.get('ref'), str):
            return kind['ref']
        if isinstance(kind.get('array'), dict):
            return ref_of(kind['array'])
    return None


def is_string(kind, value_types):
    if kind == 'string':
        return True
    if isinstance(kind, dict) and isinstance(kind.get('value_type'), str):
        value = value_types.get(kind['value_type'])
        return isinstance(value, dict) and value.get('base') == 'string'
    return False


def vague(name):
    return name.split('_')[-1] in VAGUE


def mentions(name, text):
    return re.search(r'(?<![A-Za-z0-9_])' + re.escape(name) + r'(?![A-Za-z0-9_])', text) is not None


def properties(schema):
    """(object type, property, declaration) in the schema's order."""
    for type_name, declared in members(schema.get('object_types'), 'object_types').items():
        for prop, decl in members(members(declared, 'object type ' + type_name).get('properties'), 'properties').items():
            yield type_name, prop, members(decl, 'property ' + type_name + '.' + prop)


def no_description(schema):
    found = []
    for type_name, prop, decl in properties(schema):
        text = decl.get('description')
        if not (isinstance(text, str) and text.strip()):
            found.append(type_name + '.' + prop)
    return found


def string_key(schema):
    types = members(schema.get('object_types'), 'object_types')
    value_types = members(schema.get('value_types'), 'value_types')
    found = []
    for type_name, prop, decl in properties(schema):
        stem = re.sub(r'_(key|id)\Z', '', prop)
        if (prop in types or stem in types) and is_string(decl.get('type'), value_types):
            found.append(type_name + '.' + prop)
    return found


def rule_types(rule):
    """The object types one rule of an action names."""
    named = [rule[k] for k in TYPE_RULES if isinstance(rule.get(k), str)]
    clear = rule.get('clear_reference')
    if isinstance(clear, dict) and isinstance(clear.get('object_type'), str):
        named.append(clear['object_type'])
    return named


def action_rules(schema):
    for name, action in members(schema.get('action_types'), 'action_types').items():
        rules = members(action, 'action type ' + name).get('rules')
        if rules is None:
            rules = []
        if not isinstance(rules, list) or not all(isinstance(r, dict) for r in rules):
            raise Unreadable('rules of action type %s are not a list of objects' % name)
        yield name, rules


def unreferenced_type(schema):
    named = set()
    for _, _, decl in properties(schema):
        target = ref_of(decl.get('type'))
        if target:
            named.add(target)
    for link in members(schema.get('link_types'), 'link_types').values():
        for end in ('from', 'to'):
            if isinstance(members(link, 'link type').get(end), str):
                named.add(link[end])
    for _, rules in action_rules(schema):
        for rule in rules:
            named.update(rule_types(rule))
    for view in members(schema.get('views'), 'views').values():
        if isinstance(members(view, 'view').get('object_type'), str):
            named.add(view['object_type'])
    texts = [json.dumps(f, sort_keys=True) for f in members(schema.get('functions'), 'functions').values()]
    found = []
    for type_name in members(schema.get('object_types'), 'object_types'):
        if type_name not in named and not any(mentions(type_name, text) for text in texts):
            found.append(type_name)
    return found


def single_property_action(schema):
    found = []
    for name, rules in action_rules(schema):
        if len(rules) != 1:
            continue
        rule = rules[0]
        if isinstance(rule.get('clear_reference'), dict) or isinstance(rule.get('set_reference'), dict):
            found.append(name)
        elif isinstance(rule.get('modify_object'), str) and len(members(rule.get('set'), 'set of ' + name)) == 1:
            found.append(name)
    return found


def vague_name(schema):
    found = [t for t in members(schema.get('object_types'), 'object_types') if vague(t)]
    found += [t + '.' + p for t, p, _ in properties(schema) if vague(p)]
    found += [a for a in members(schema.get('action_types'), 'action_types') if vague(a)]
    return found


FINDERS = {
    'no_description': no_description,
    'string_key': string_key,
    'unreferenced_type': unreferenced_type,
    'single_property_action': single_property_action,
    'vague_name': vague_name,
}


def debt_of(data):
    """{class: [name, ...]} of the debt file, in the stated form."""
    debt = members(data.get('debt'), 'debt')
    for cls, names in debt.items():
        if cls not in CLASSES:
            raise Unreadable('debt names the class %r, which is none of the five' % cls)
        if not isinstance(names, list) or not all(isinstance(n, str) for n in names):
            raise Unreadable('debt of %s is not a list of strings' % cls)
    return {cls: debt.get(cls, []) for cls in CLASSES}


def waivers_of(data):
    waivers = data.get('waivers', [])
    if not isinstance(waivers, list):
        raise Unreadable('waivers is not a list')
    for waiver in waivers:
        if not isinstance(waiver, dict) or not isinstance(waiver.get('class'), str) \
                or not isinstance(waiver.get('name'), str):
            raise Unreadable('a waiver is not an object with a string class and name')
    return waivers


def head_date(root):
    """The calendar date of HEAD's committer date, as Git writes it, or None."""
    try:
        done = subprocess.run(['git', '-C', root, 'log', '-1', '--format=%cI', 'HEAD'], capture_output=True, text=True)
        stamp = done.stdout.strip()
        if done.returncode != 0 or not DATE.match(stamp[:10]):
            return None
        return datetime.date.fromisoformat(stamp[:10])
    except (OSError, ValueError):
        return None


def as_date(text):
    if not isinstance(text, str) or not DATE.match(text):
        return None
    try:
        return datetime.date.fromisoformat(text)
    except ValueError:
        return None


def given(waiver, member):
    value = waiver.get(member)
    return isinstance(value, str) and value.strip() != ''


def load_base_debt(root, spec):
    """Load base debt JSON from a local file path or `<git-ref>:ci/schema-design-debt.json`."""
    if spec.startswith('-'):
        raise Unreadable('invalid base debt ref %r' % spec)
    looks_like_path = os.sep in spec or spec.startswith('.') or spec.endswith('.json')
    if not looks_like_path:
        try:
            check = subprocess.run(
                ['git', '-C', root, 'rev-parse', '--verify', '--quiet', '%s^{commit}' % spec],
                capture_output=True,
                text=True,
            )
            if check.returncode == 0:
                looks_like_path = False
            else:
                looks_like_path = True
        except OSError:
            looks_like_path = True
    if looks_like_path:
        candidates = [spec] if os.path.isabs(spec) else [os.path.join(root, spec), spec]
        for path in candidates:
            if os.path.isfile(path):
                try:
                    with open(path, encoding='utf-8') as handle:
                        data = json.load(handle)
                except (OSError, ValueError) as error:
                    raise Unreadable('cannot read base debt %s: %s' % (spec, type(error).__name__))
                if not isinstance(data, dict):
                    raise Unreadable('base debt %s is not a JSON object' % spec)
                return debt_of(data)
    try:
        done = subprocess.run(
            ['git', '-C', root, 'show', '%s:%s' % (spec, DEBT)],
            capture_output=True,
            text=True,
        )
    except OSError as error:
        raise Unreadable('cannot read base debt %s: %s' % (spec, type(error).__name__))
    if done.returncode != 0:
        raise Unreadable('cannot read base debt %s:%s' % (spec, DEBT))
    try:
        data = json.loads(done.stdout)
    except ValueError as error:
        raise Unreadable('base debt %s is not valid JSON: %s' % (spec, type(error).__name__))
    if not isinstance(data, dict):
        raise Unreadable('base debt %s is not a JSON object' % spec)
    return debt_of(data)


def run(root, schema_path=None, max_debt=None, base_debt=None):
    schema = load(root, SCHEMA if schema_path is None else schema_path)
    if schema_path is None:
        data = load(root, DEBT)
        debt = debt_of(data)
        waivers = waivers_of(data)
    else:
        debt = {cls: [] for cls in CLASSES}
        waivers = []
    base = load_base_debt(root, base_debt) if base_debt is not None else None
    offenders = {cls: list(dict.fromkeys(FINDERS[cls](schema))) for cls in CLASSES}
    today = None
    if waivers:
        today = head_date(root)
        if today is None:
            raise Unreadable('cannot read the committer date of HEAD of %s' % root)
    errors = []
    for cls in CLASSES:
        seen = set()
        for name in debt[cls]:
            if name in seen:
                errors.append('duplicate debt %s %s' % (cls, name))
            elif name not in offenders[cls]:
                errors.append('stale debt %s %s' % (cls, name))
            seen.add(name)
        if base is not None:
            base_names = set(base[cls])
            for name in dict.fromkeys(debt[cls]):
                if name not in base_names:
                    errors.append('new debt %s %s' % (cls, name))
    if len(waivers) > MAX_WAIVERS:
        errors.append('%d waivers, at most %d' % (len(waivers), MAX_WAIVERS))
    waived = {cls: set() for cls in CLASSES}
    for waiver in waivers:
        cls, name = waiver['class'], waiver['name']
        label = 'waiver %s %s' % (cls, name)
        if cls not in CLASSES or name not in offenders[cls]:
            errors.append(label + ' is no offender')
        elif name in debt[cls]:
            errors.append(label + ' is also in debt')
        else:
            waived[cls].add(name)
        for member in ('reason', 'owner', 'until'):
            if not given(waiver, member):
                errors.append('%s has no %s' % (label, member))
        if given(waiver, 'until'):
            until = as_date(waiver['until'])
            if until is None:
                errors.append(label + ' has an until that is not a date YYYY-MM-DD')
            elif until < today:
                errors.append(label + ' is past its until')
            elif (until - today).days > MAX_DAYS:
                errors.append('%s has an until more than %d days after HEAD' % (label, MAX_DAYS))
    lines, new = [], []
    total = n_debt = n_waived = 0
    for cls in CLASSES:
        found = offenders[cls]
        in_debt = [n for n in found if n in debt[cls]]
        in_waiver = [n for n in found if n not in debt[cls] and n in waived[cls]]
        lines.append('%s %d debt %d waived %d' % (cls, len(found), len(in_debt), len(in_waiver)))
        loose = [n for n in found if n not in in_debt and n not in in_waiver]
        new.extend('offender %s %s' % (cls, n) for n in loose[:LISTED])
        total += len(found)
        n_debt += len(in_debt)
        n_waived += len(in_waiver)
    if max_debt is not None and n_debt > max_debt:
        errors.append('debt %d exceeds max %d' % (n_debt, max_debt))
    outside = total - n_debt - n_waived
    lines.extend(new)
    lines.extend('error ' + e for e in errors)
    lines.append('schema-design: %d offenders, %d debt, %d waived, %d errors' % (total, n_debt, n_waived, len(errors)))
    return lines, 1 if outside or errors else 0


def parse_non_neg_int(value):
    if not re.fullmatch(r'[0-9]+', value):
        return None
    return int(value)


def parse_args(argv):
    schema_path = None
    max_debt = None
    base_debt = None
    positional = []
    i = 1
    while i < len(argv):
        arg = argv[i]
        if arg == '--schema':
            if schema_path is not None or i + 1 >= len(argv) or not argv[i + 1]:
                return None, None, None, None
            schema_path = argv[i + 1]
            i += 2
        elif arg.startswith('--schema='):
            value = arg.split('=', 1)[1]
            if schema_path is not None or not value:
                return None, None, None, None
            schema_path = value
            i += 1
        elif arg == '--max-debt':
            if max_debt is not None or i + 1 >= len(argv):
                return None, None, None, None
            parsed = parse_non_neg_int(argv[i + 1])
            if parsed is None:
                return None, None, None, None
            max_debt = parsed
            i += 2
        elif arg.startswith('--max-debt='):
            parsed = parse_non_neg_int(arg.split('=', 1)[1])
            if max_debt is not None or parsed is None:
                return None, None, None, None
            max_debt = parsed
            i += 1
        elif arg == '--base-debt':
            if base_debt is not None or i + 1 >= len(argv) or not argv[i + 1]:
                return None, None, None, None
            base_debt = argv[i + 1]
            i += 2
        elif arg.startswith('--base-debt='):
            value = arg.split('=', 1)[1]
            if base_debt is not None or not value:
                return None, None, None, None
            base_debt = value
            i += 1
        elif arg.startswith('-'):
            return None, None, None, None
        else:
            positional.append(arg)
            i += 1
    if len(positional) > 1:
        return None, None, None, None
    return (positional[0] if positional else '.'), schema_path, max_debt, base_debt


def main(argv):
    root, schema_path, max_debt, base_debt = parse_args(argv)
    if root is None:
        print(
            'usage: ci/check-schema-design.py [--schema <path>] [--max-debt <n>] '
            '[--base-debt <path-or-git-ref>] [<repository root>]',
            file=sys.stderr,
        )
        return 2
    try:
        lines, code = run(root, schema_path=schema_path, max_debt=max_debt, base_debt=base_debt)
    except Unreadable as error:
        print('schema-design: %s' % error, file=sys.stderr)
        return 2
    except (AttributeError, TypeError) as error:
        print('schema-design: the schema or the debt file is not of the stated form (%s)' % type(error).__name__,
              file=sys.stderr)
        return 2
    print('\n'.join(lines))
    return code


if __name__ == '__main__':
    sys.exit(main(sys.argv))
