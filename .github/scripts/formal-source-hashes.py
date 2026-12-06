#!/usr/bin/env python3
"""Check that every item a formal skill maps still has its recorded hash.

An item's hash covers its own text only, so tests and unrelated functions can't trip the check,
and moving it changes nothing. The new hash rides in the commit that changes the item.
"""
import argparse
import hashlib
import importlib.machinery
import importlib.util
import json
from pathlib import Path
import re
import sys

CONST = re.compile(r'(?:pub(?:\([^)]*\))?\s+)?const\s+(?:mut\s+)?([A-Za-z_][A-Za-z0-9_]*)\s*:')
IMPL_TYPE = re.compile(r'(?:dyn\s+|&\s*(?:mut\s+)?)*(?:[A-Za-z_][A-Za-z0-9_]*::)*([A-Za-z_][A-Za-z0-9_]*)')
HASHED_KINDS = ('fn', 'struct', 'enum', 'trait')


def load_parser():
    path = str(Path(__file__).resolve().with_name('changed-tests'))
    loader = importlib.machinery.SourceFileLoader('changed_tests', path)
    spec = importlib.util.spec_from_loader('changed_tests', loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


PARSER = load_parser()


class Problem(Exception):
    pass


def impl_type(header):
    """The type an impl block is for: `impl<R> Engine<R>` and `impl Tr for Engine` are `Engine`."""
    rest = header.strip().removeprefix('impl')
    if rest.startswith('<'):
        depth = 0
        for number, char in enumerate(rest):
            depth += (char == '<') - (char == '>')
            if depth == 0:
                rest = rest[number + 1:]
                break
    rest = re.split(r'\bwhere\b', rest)[0]
    if ' for ' in rest:
        rest = rest.split(' for ', 1)[1]
    match = IMPL_TYPE.match(rest.strip())
    return match.group(1) if match else rest.strip()


def digest(lines, start, end):
    """Hash of lines start..end without their common indentation and trailing whitespace."""
    block = lines[start:end + 1]
    width = min(PARSER.indent(line) for line in block if line.strip())
    text = '\n'.join(line[width:].rstrip() if line.strip() else '' for line in block)
    return hashlib.sha256(text.encode('utf-8')).hexdigest()


def constants(lines, in_code, items, start, end):
    """Hashes of the non-test consts between start and end, outside every item but inline modules."""
    found = {}
    taken = set()
    for item in items:
        taken.update(range(item.start, item.end + 1))
    for number in range(start, end):
        if number in taken or not in_code[number]:
            continue
        match = CONST.match(lines[number].strip())
        if not match:
            continue
        last = PARSER.statement_end(lines, in_code, number, end)
        first = number
        while first > start and lines[first - 1].strip().startswith(('//', '#[')):
            first -= 1
        found.setdefault(match.group(1), []).append(digest(lines, first, last))
    for item in items:
        if item.kind == 'mod' and not item.is_test and item.children:
            for name, hashes in constants(lines, in_code, item.children, item.start, item.end).items():
                found.setdefault(name, []).extend(hashes)
    return found


def item_hashes(text):
    """{name: [hash, ...]} for every non-test item a skill can map; one hash per match."""
    lines = text.split('\n')
    in_code = PARSER.code_lines(text)
    roots = PARSER.parse(lines, in_code, 0, len(lines), False)
    found = {}

    def add(name, start, end):
        found.setdefault(name, []).append(digest(lines, start, end))

    def walk(items, owner):
        for item in items:
            if item.is_test:
                continue
            if item.kind == 'impl':
                walk(item.children, impl_type(item.name))
            elif item.kind == 'mod':
                walk(item.children, owner)
            elif item.kind == 'fn':
                add(f'{owner}::{item.name}' if owner else item.name, item.start, item.end)
            elif item.kind in ('struct', 'enum', 'trait'):
                add(item.name, item.start, item.end)
                walk(item.children, item.name)

    walk(roots, None)
    for name, hashes in constants(lines, in_code, roots, 0, len(lines)).items():
        found.setdefault(name, []).extend(hashes)
    return found


def drift(label, relative, what):
    return Problem(f'SOURCE DRIFT {label}: {relative} {what}; follow {label}/SKILL.md “When the covered code changes”.')


def parse_file(root, label, relative):
    """{name: [hash, ...]} for the file; raises Problem when it is missing or unreadable."""
    path = root / relative
    if not path.is_file():
        raise drift(label, relative, 'is missing')
    try:
        return item_hashes(path.read_text(encoding='utf-8'))
    except (PARSER.Unreadable, UnicodeDecodeError) as error:
        raise Problem(f'INVALID {label}: {relative}: {error}') from error


def lookup(found, label, relative, name):
    """The one hash of the named item; raises Problem when it has none or several."""
    matches = found.get(name, [])
    if not matches:
        raise drift(label, relative, f'{name} is missing')
    if len(matches) > 1:
        raise drift(label, relative, f'{name} is ambiguous ({len(matches)} matches)')
    return matches[0]


def covers_errors(root, skill, files):
    skill_md = skill / 'SKILL.md'
    if not skill_md.is_file():
        return []
    lines = [
        line.removeprefix('Covers:') for line in skill_md.read_text(encoding='utf-8').splitlines()
        if line.startswith('Covers:')
    ]
    if not lines:
        return []
    globs = []
    for token in ' '.join(lines).split():
        if len(token) >= 2 and token[0] == token[-1] and token[0] in "'\"":
            token = token[1:-1]
        globs.append(token)
    expected = [*files, f'{skill.relative_to(root).as_posix()}/**']
    if sorted(globs) == sorted(expected):
        return []
    return [f'COVERS DRIFT {skill_md.relative_to(root)}: list the source.json files and the skill directory glob']


def read_inventory(source):
    inventory = json.loads(source.read_text(encoding='utf-8'))
    files = inventory['files']
    if not isinstance(files, dict) or not files:
        raise ValueError('source.json files must be a non-empty object')
    for entry in files.values():
        if not isinstance(entry['items'], dict) or not entry['items']:
            raise ValueError('source.json items must be a non-empty object')
    return inventory


def check(root, source):
    """The problems with one skill's recorded items, as messages."""
    label = source.parent.relative_to(root).as_posix()
    inventory = read_inventory(source)
    errors = []
    for relative, entry in inventory['files'].items():
        try:
            found = parse_file(root, label, relative)
        except Problem as problem:
            errors.append(str(problem))
            continue
        for name, recorded in entry['items'].items():
            try:
                if lookup(found, label, relative, name) != recorded:
                    errors.append(str(drift(label, relative, f'{name} changed')))
            except Problem as problem:
                errors.append(str(problem))
    return errors + covers_errors(root, source.parent, inventory['files'])


def update(root, source):
    """Rewrite the skill's hashes from the working tree; returns the changed (file, item) pairs."""
    label = source.parent.relative_to(root).as_posix()
    inventory = read_inventory(source)
    changed = []
    for relative, entry in inventory['files'].items():
        found = parse_file(root, label, relative)
        current = {name: lookup(found, label, relative, name) for name in entry['items']}
        changed += [(relative, name) for name, recorded in entry['items'].items() if current[name] != recorded]
        entry['items'] = current
    source.write_text(json.dumps(inventory, indent=2) + '\n', encoding='utf-8')
    return changed


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[2])
    which = parser.add_mutually_exclusive_group()
    which.add_argument('--skill', help='check only this skill')
    which.add_argument('--update', metavar='SKILL', help="rewrite this skill's hashes from the working tree")
    args = parser.parse_args()
    root = args.root.resolve()
    pattern = f'{args.skill or args.update}/source.json' if args.skill or args.update else 'formal-*/source.json'
    skills = sorted((root / '.agents/skills').glob(pattern))
    if not skills:
        print(f'formal source hashes: no {pattern} under {root}', file=sys.stderr)
        return 1

    failed = False
    for source in skills:
        try:
            if args.update:
                for relative, name in update(root, source):
                    print(f'UPDATED {relative} {name}')
            else:
                for error in check(root, source):
                    print(error, file=sys.stderr)
                    failed = True
        except Problem as problem:
            print(problem, file=sys.stderr)
            failed = True
        except (OSError, KeyError, TypeError, ValueError, json.JSONDecodeError) as error:
            print(f'INVALID {source.relative_to(root)}: {error}', file=sys.stderr)
            failed = True

    if failed:
        return 1
    if not args.update:
        print(f'PASS: mapped items match for {len(skills)} formal skills.')
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
