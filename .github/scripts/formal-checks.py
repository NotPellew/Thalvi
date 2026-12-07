#!/usr/bin/env python3
"""Run the formal checkers a pull request or a heavy run selects.

EVENT=pull_request reads BASE and HEAD; an unusable comparison runs every
skill. push, schedule, workflow_dispatch, and workflow_call run every skill
when SCOPE is all (or unset) and none otherwise. Any other event, including
an unset one, runs every skill.
"""
import argparse
import json
import os
from pathlib import Path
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


def git_env():
    env = os.environ.copy()
    for name in REDIRECTS:
        env.pop(name, None)
    return env


def git(root, *args):
    return subprocess.run(
        ['git', '-C', str(root), *args],
        capture_output=True,
        env=git_env(),
    )


def discover(root):
    base = root / '.agents' / 'skills'
    if not base.is_dir():
        return []
    skills = []
    for skill in sorted(base.glob('formal-*')):
        if skill.is_dir() and skill.name != 'formal-setup' and (skill / 'scripts' / 'check.py').is_file():
            skills.append(skill)
    return skills


def matches(root, skill, paths):
    source = skill / 'source.json'
    try:
        files = json.loads(source.read_text(encoding='utf-8'))['files']
        if not isinstance(files, dict) or not files:
            raise ValueError('source.json files must be a non-empty object')
    except (OSError, KeyError, TypeError, ValueError) as error:
        raise ValueError(f'INVALID {source.relative_to(root)}: {error}') from error
    prefix = skill.relative_to(root).as_posix() + '/'
    return bool(paths.intersection(files)) or any(path.startswith(prefix) for path in paths)


def changed_files(root, base, head):
    if not base or not head:
        return None
    result = git(root, 'diff', '--name-only', '--no-renames', '-z', f'{base}...{head}', '--')
    if result.returncode != 0:
        return None
    return {os.fsdecode(name) for name in result.stdout.split(b'\0') if name}


def choose(root, event, scope, base, head):
    skills = discover(root)
    if event == 'pull_request':
        files = changed_files(root, base, head)
        if files is None:
            return skills, 'unusable'
        return [skill for skill in skills if matches(root, skill, files)], 'diff'
    if event in HEAVY and scope not in ('', 'all'):
        return [], 'scoped'
    # Local, heavy at scope all, and any event this script does not know: run every skill.
    return skills, 'all'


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
        chosen, reason = choose(
            root,
            os.environ.get('EVENT', ''),
            os.environ.get('SCOPE', ''),
            os.environ.get('BASE', ''),
            os.environ.get('HEAD', ''),
        )
    except ValueError as error:
        print(error, file=sys.stderr)
        return 1
    if reason == 'unusable':
        print('formal checks: PR comparison is unusable, so every formal skill runs', file=sys.stderr)
    if args.plan:
        print('skills=' + ','.join(skill.name for skill in chosen))
        return 0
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
