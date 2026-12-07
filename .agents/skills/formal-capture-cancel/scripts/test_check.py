#!/usr/bin/env python3
"""A replay that cannot find a piece of runner source must fail naming it, before any build."""
import json
import os
import shutil
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SKILL = Path(__file__).resolve().parents[1]
REPO = SKILL.parents[2]
REDIRECTS = (
    'GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE',
    'GIT_OBJECT_DIRECTORY', 'GIT_ALTERNATE_OBJECT_DIRECTORIES',
)


class RunnerSource(unittest.TestCase):
    def test_a_renamed_runner_piece_fails_the_replay_before_any_build(self):
        with tempfile.TemporaryDirectory(prefix='thalvi-cancel-repro-test-') as outside:
            scratch = Path(outside)
            root = scratch / 'repo'
            root.mkdir()
            for relative in (
                '.github/scripts/formal-source-hashes.py', '.github/scripts/changed-tests',
                'Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml',
            ):
                target = root / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(REPO / relative, target)
            skill = root / '.agents' / 'skills' / 'formal-capture-cancel'
            shutil.copytree(SKILL, skill, ignore=shutil.ignore_patterns('__pycache__'))
            sources = json.loads((skill / 'source.json').read_text(encoding='utf-8'))['files']
            for relative in sources:
                target = root / relative
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(REPO / relative, target)
            runner = root / 'crates/thalvi-app/src/runner.rs'
            runner.write_text(runner.read_text(encoding='utf-8').replace(
                '/// The saved microphone choice', '/// The chosen microphone'))
            subprocess.run(['git', '-C', str(root), 'init', '-q'], check=True)
            subprocess.run(['git', '-C', str(root), 'add', '.'], check=True)
            env = os.environ.copy()
            for name in REDIRECTS:
                env.pop(name, None)
            env['XDG_CACHE_HOME'] = str(scratch / 'cache')
            env['TMPDIR'] = str(scratch / 'tmp')
            (scratch / 'tmp').mkdir()
            done = subprocess.run(
                [sys.executable, str(skill / 'scripts' / 'repro.py')],
                capture_output=True, text=True, env=env, timeout=120,
            )
            self.assertEqual(done.returncode, 2, done.stdout + done.stderr)
            self.assertNotIn('EVIDENCE=', done.stdout, done.stderr)
            self.assertIn('The saved microphone choice', done.stderr)
            self.assertIn('runner.rs', done.stderr)


if __name__ == '__main__':
    unittest.main()
