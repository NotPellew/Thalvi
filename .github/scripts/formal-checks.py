#!/usr/bin/env python3
"""Run the formal checkers a pull request or a heavy run selects.

EVENT=pull_request compares BASE and HEAD and runs a skill when an item its
source.json lists, or a file in its folder, changed; an unusable comparison
runs every skill. push, schedule, workflow_dispatch, and workflow_call run
every skill when SCOPE is all (or unset) and none otherwise. Any other event,
including an unset one, runs every skill.

A listed item that the checkout no longer has fails every run.
"""
import argparse
import importlib.machinery
import importlib.util
import json
import os
from pathlib import Path
import re
import shlex
import subprocess
import sys
import tempfile

# A caller can point Git at another checkout. Selection has to read this one.
REDIRECTS = (
    'GIT_DIR',
    'GIT_WORK_TREE',
    'GIT_INDEX_FILE',
    'GIT_OBJECT_DIRECTORY',
    'GIT_ALTERNATE_OBJECT_DIRECTORIES',
)
HEAVY = {'push', 'schedule', 'workflow_dispatch', 'workflow_call'}
CONST = re.compile(r'(?:pub(?:\([^)]*\))?\s+)?const\s+([A-Za-z_][A-Za-z0-9_]*)\s*:')
IMPL_TYPE = re.compile(r'(?:dyn\s+|&\s*(?:mut\s+)?)*(?:[A-Za-z_][A-Za-z0-9_]*::)*([A-Za-z_][A-Za-z0-9_]*)')


def load_parser():
    path = str(Path(__file__).resolve().with_name('changed-tests'))
    loader = importlib.machinery.SourceFileLoader('changed_tests', path)
    spec = importlib.util.spec_from_loader('changed_tests', loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


PARSER = load_parser()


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


def item_text(lines, start, end):
    """Lines start..end without their common indentation and trailing whitespace."""
    block = lines[start:end + 1]
    width = min(PARSER.indent(line) for line in block if line.strip())
    return '\n'.join(line[width:].rstrip() if line.strip() else '' for line in block)


def constants(lines, in_code, items, start, end):
    """Texts of the non-test consts between start and end, outside every item but inline modules."""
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
        found.setdefault(match.group(1), []).append(item_text(lines, first, last))
    for item in items:
        if item.kind == 'mod' and not item.is_test and item.children:
            for name, texts in constants(lines, in_code, item.children, item.start, item.end).items():
                found.setdefault(name, []).extend(texts)
    return found


def rust_items(text):
    """{name: [text, ...]} for every non-test item a skill can list; one text per match."""
    lines = text.split('\n')
    in_code = PARSER.code_lines(text)
    roots = PARSER.parse(lines, in_code, 0, len(lines), False)
    found = {}

    def add(name, start, end):
        found.setdefault(name, []).append(item_text(lines, start, end))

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
    for name, texts in constants(lines, in_code, roots, 0, len(lines)).items():
        found.setdefault(name, []).extend(texts)
    return found


def git_env():
    env = os.environ.copy()
    for name in REDIRECTS:
        env.pop(name, None)
    return env


def git(root, *args):
    return subprocess.run(
        ['git', '-C', str(root), *args],
        capture_output=True,
        check=True,
        env=git_env(),
    ).stdout


def discover(root):
    base = root / '.agents' / 'skills'
    if not base.is_dir():
        return []
    skills = []
    for skill in sorted(base.glob('formal-*')):
        if skill.is_dir() and skill.name != 'formal-setup' and (skill / 'scripts' / 'check.py').is_file():
            skills.append(skill)
    return skills


def listed_items(root, skill):
    """{file: [item name, ...]} from the skill's source.json."""
    source = skill / 'source.json'
    try:
        files = json.loads(source.read_text(encoding='utf-8'))['files']
        if not isinstance(files, dict) or not files:
            raise ValueError('files must be a non-empty object')
        if not all(isinstance(names, list) and names for names in files.values()):
            raise ValueError('every file must list its items')
    except (OSError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f'INVALID {source.relative_to(root).as_posix()}: {error}') from error
    return files


def inventory_errors(root, skill, files):
    """What the skill lists but the checkout lacks, and a `Covers:` line that names other files."""
    folder = skill.relative_to(root).as_posix()
    errors = []
    for relative, names in files.items():
        try:
            found = rust_items((root / relative).read_text(encoding='utf-8'))
        except (OSError, UnicodeDecodeError, PARSER.Unreadable) as error:
            errors.append(f'UNREADABLE {folder}: {relative}: {error}')
            continue
        errors += [
            f'MISSING {folder}: {relative} has no {name}; follow SKILL.md “When the covered code changes”, '
            'then correct source.json' for name in names if name not in found
        ]
    lines = (skill / 'SKILL.md').read_text(encoding='utf-8').splitlines()
    covers = [glob for line in lines if line.startswith('Covers:') for glob in shlex.split(line)[1:]]
    if covers and sorted(covers) != sorted([*files, f'{folder}/**']):
        errors.append(f'COVERS DRIFT {folder}/SKILL.md: list the source.json files and the skill directory glob')
    return errors


def changed_blobs(root, base, head):
    """{path: (old blob, new blob)} for the files changed since the merge base."""
    fields = git(root, 'diff', '--raw', '--no-abbrev', '--no-renames', '-z', f'{base}...{head}', '--').split(b'\0')
    return {
        os.fsdecode(path): tuple(entry.decode().split()[2:4])
        for entry, path in zip(fields[::2], fields[1::2])
    }


def blob_items(root, blob):
    if not blob.strip('0'):
        return {}
    return rust_items(git(root, 'cat-file', 'blob', blob).decode('utf-8'))


def changes(root, skill, files, blobs):
    """{file: [changed item, ...]} for the skill's listed items, and its folder with the changed files in it."""
    found = {}
    for relative in files.keys() & blobs.keys():
        old, new = (blob_items(root, blob) for blob in blobs[relative])
        found[relative] = [name for name in files[relative] if old.get(name) != new.get(name)]
    folder = skill.relative_to(root).as_posix() + '/'
    found[folder] = [path.removeprefix(folder) for path in blobs if path.startswith(folder)]
    return {path: names for path, names in sorted(found.items()) if names}


def choose(root, inventory, event, scope, base, head):
    """The skills to run, each with what changed for it, and why the comparison is unusable, if it is."""
    every = {skill: {} for skill in inventory}
    if event == 'pull_request':
        if not base or not head:
            return every, 'BASE or HEAD is not set'
        try:
            blobs = changed_blobs(root, base, head)
            compared = {skill: changes(root, skill, files, blobs) for skill, files in inventory.items()}
        except subprocess.CalledProcessError as error:
            return every, ' '.join(error.stderr.decode('utf-8', 'replace').split())
        except (PARSER.Unreadable, UnicodeDecodeError) as error:
            return every, str(error)
        return {skill: changed for skill, changed in compared.items() if changed}, None
    if event in HEAVY and scope not in ('', 'all'):
        return {}, None
    # Local, heavy at scope all, and any event this script does not know: run every skill.
    return every, None


def report(chosen, unusable):
    """Markdown that tells the author which model to compare with which changed items."""
    lines = []
    if unusable is not None:
        lines.append(f'- PR comparison is unusable, so every formal skill runs: {unusable}')
    for skill, changed in chosen.items():
        if changed:
            lines.append(f'- `{skill.name}` runs. Check that the model still describes what changed:')
            lines += [f'  - `{path}`: ' + ', '.join(f'`{name}`' for name in names) for path, names in changed.items()]
    return '\n'.join(lines)


def run(root, argv):
    print('==> ' + ' '.join(argv), flush=True)
    return subprocess.run(argv, cwd=root).returncode


def chart_fresh(root, skill):
    chart = skill / 'chart.mmd'
    with tempfile.TemporaryDirectory(prefix='thalvi-formal-chart-') as scratch:
        generated = Path(scratch) / chart.name
        code = run(root, [
            sys.executable, str(skill / 'scripts' / 'check.py'), 'chart', '--out', str(generated),
        ])
        if code != 0:
            print(f'CHART {skill.name}: generator exited {code}', file=sys.stderr)
            return code
        if not (chart.is_file() and generated.is_file()) or generated.read_bytes() != chart.read_bytes():
            print(f'STALE CHART {skill.name}: chart.mmd does not match the model', file=sys.stderr)
            return 1
    print(f'CHART {skill.name}: matches the model')
    return 0


def execute(root, skill):
    check = skill / 'scripts' / 'check.py'
    code = run(root, [sys.executable, str(check)])
    if code != 0:
        return code
    code = run(root, [sys.executable, str(check), '--self-test'])
    if code != 0:
        return code
    if any(skill.glob('*.tla')):
        code = chart_fresh(root, skill)
        if code != 0:
            return code
    helper = skill / 'scripts' / 'test_check.py'
    if helper.is_file():
        code = run(root, [sys.executable, str(helper)])
        if code != 0:
            return code
    replay = skill / 'scripts' / 'repro.py'
    if replay.is_file():
        return run(root, [sys.executable, str(replay)])
    return 0


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path, default=Path(__file__).resolve().parents[2])
    parser.add_argument('--plan', action='store_true', help='print skills=<names> and run nothing')
    args = parser.parse_args()
    root = args.root.resolve()
    try:
        inventory = {skill: listed_items(root, skill) for skill in discover(root)}
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1
    errors = [error for skill, files in inventory.items() for error in inventory_errors(root, skill, files)]
    if errors:
        print('\n'.join(errors), file=sys.stderr)
        return 1
    chosen, unusable = choose(
        root,
        inventory,
        os.environ.get('EVENT', ''),
        os.environ.get('SCOPE', ''),
        os.environ.get('BASE', ''),
        os.environ.get('HEAD', ''),
    )
    summary = report(chosen, unusable)
    if summary:
        print(summary, file=sys.stderr, flush=True)
    if args.plan:
        print('skills=' + ','.join(skill.name for skill in chosen))
        return 0
    if summary and 'GITHUB_STEP_SUMMARY' in os.environ:
        with open(os.environ['GITHUB_STEP_SUMMARY'], 'a', encoding='utf-8') as page:
            page.write(f'### Formal models\n\n{summary}\n')
    if not chosen:
        print('formal checks: no covered change; checkers not run')
        return 0
    print('formal checks: running ' + ', '.join(skill.name for skill in chosen))
    for skill in chosen:
        code = execute(root, skill)
        if code != 0:
            return code
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
