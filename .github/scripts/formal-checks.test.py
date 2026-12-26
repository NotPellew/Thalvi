#!/usr/bin/env python3
"""A formal run must follow the listed items that a diff changes, and a stale chart must fail closed."""
import json
import os
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / 'formal-checks.py'
SKILLS = {
    'formal-capture-cancel': 'crates/thalvi-app/src/runner.rs',
    'formal-config-save': 'crates/thalvi-app/src/settings.rs',
    'formal-hold-keys': 'crates/thalvi-desktop/src/hold.rs',
}
CHARTS = {'formal-capture-cancel', 'formal-config-save'}
ALL = 'formal-capture-cancel,formal-config-save,formal-hold-keys'
CHECK_PY = """import os
import sys
from pathlib import Path

skill = Path(__file__).resolve().parents[1]
if len(sys.argv) > 1 and sys.argv[1] == 'chart':
    mode = 'CHART'
elif '--self-test' in sys.argv:
    mode = 'SELF_TEST'
else:
    mode = 'CHECK'
ran = skill / 'ran.txt'
previous = ran.read_text() if ran.is_file() else ''
ran.write_text(previous + mode + '\\n')
if mode == 'CHART':
    output = Path(sys.argv[sys.argv.index('--out') + 1])
    generated = b'graph\\n'
    if os.environ.get('FORMAL_FAKE_STALE') == '1':
        generated += b'drift\\n'
    output.write_bytes(generated)
raise SystemExit(int(os.environ.get('FORMAL_FAKE_EXIT_' + mode, '0')))
"""
HELPER_PY = """import os
import sys
from pathlib import Path

skill = Path(__file__).resolve().parents[1]
ran = skill / 'ran.txt'
previous = ran.read_text() if ran.is_file() else ''
ran.write_text(previous + 'HELPER\\n')
raise SystemExit(int(os.environ.get('FORMAL_FAKE_EXIT_HELPER', '0')))
"""
REPLAY_PY = """import os
import sys
from pathlib import Path

skill = Path(__file__).resolve().parents[1]
ran = skill / 'ran.txt'
previous = ran.read_text() if ran.is_file() else ''
ran.write_text(previous + 'REPLAY\\n')
print('PASS: fake replay')
raise SystemExit(int(os.environ.get('FORMAL_FAKE_EXIT_REPLAY', '0')))
"""

COVERED = 'fn listed() -> u8 {\n    1\n}\n\nfn other() -> u8 {\n    2\n}\n'
FILE = 'crates/a.rs'
FREE = 'fn free() -> u8 {\n    3\n}\n'
SOURCE = '''//! Demo.

use std::fmt;

const LIMIT: u32 = 3;

/// The codes.
const CODES: [(&str, u16); 2] = [
    ("a", 1),
    ("b", 2),
];

/// A key.
#[derive(Debug)]
struct Key {
    a: u8,
}

enum Mode {
    A,
    B,
}

trait Source {
    fn next(&mut self) -> u8;
}

impl<R, W> Engine<R, W> {
    fn run(&self) -> u8 {
        1
    }
}

impl Source for Frames {
    fn next(&mut self) -> u8 {
        2
    }
}

''' + FREE + '''
fn other() -> u8 { 4 }

fn spare() -> u8 { 5 }

#[cfg(test)]
mod tests {
    fn free() -> u8 { 99 }

    #[test]
    fn works() {}
}
'''
NAMES = ['LIMIT', 'CODES', 'Key', 'Mode', 'Source', 'Source::next', 'Engine::run', 'Frames::next', 'free', 'other']


def replaced(source, old, new):
    assert source.count(old) == 1, old
    return source.replace(old, new)


def git(repo, *args):
    subprocess.run(
        ['git', '-C', str(repo), '-c', 'user.email=test@example.com', '-c', 'user.name=test', *args],
        check=True, capture_output=True, text=True,
    )


def rev(repo):
    return subprocess.check_output(['git', '-C', str(repo), 'rev-parse', 'HEAD'], text=True).strip()


class Checkout(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.repo = Path(self.temp.name)
        self.summary = self.repo / '.git' / 'summary.md'
        git(self.repo, 'init', '-q', '-b', 'main')
        (self.repo / '.gitignore').write_text('ran.txt\n')

    def tearDown(self):
        self.temp.cleanup()

    def commit(self):
        git(self.repo, 'add', '-A')
        git(self.repo, 'commit', '-q', '--allow-empty', '-m', 'change')
        return rev(self.repo)

    def invoke(self, event, scope='', base=None, head=None, extra=None, plan=False):
        env = os.environ.copy()
        for key in (
            'EVENT', 'SCOPE', 'BASE', 'HEAD', 'GIT_DIR', 'GIT_WORK_TREE', 'GIT_INDEX_FILE',
            'GIT_OBJECT_DIRECTORY', 'GIT_ALTERNATE_OBJECT_DIRECTORIES',
            'FORMAL_FAKE_STALE', 'FORMAL_FAKE_EXIT_CHECK', 'FORMAL_FAKE_EXIT_SELF_TEST',
            'FORMAL_FAKE_EXIT_CHART', 'FORMAL_FAKE_EXIT_HELPER', 'FORMAL_FAKE_EXIT_REPLAY',
        ):
            env.pop(key, None)
        env.update(EVENT=event, SCOPE=scope, BASE='' if base is None else base, HEAD='' if head is None else head)
        env['GITHUB_STEP_SUMMARY'] = str(self.summary)
        if extra:
            env.update(extra)
        command = ['python3', str(SCRIPT), '--root', str(self.repo)]
        if plan:
            command.append('--plan')
        return subprocess.run(command, capture_output=True, text=True, env=env)


class Selection(Checkout):
    def setUp(self):
        super().setUp()
        for name, covered in SKILLS.items():
            skill = self.repo / '.agents' / 'skills' / name
            (skill / 'scripts').mkdir(parents=True)
            (skill / 'scripts' / 'check.py').write_text(CHECK_PY)
            sources = [covered]
            if name == 'formal-capture-cancel':
                sources.append('crates/thalvi-desktop/src/capture.rs')
                (skill / 'scripts' / 'repro.py').write_text(REPLAY_PY)
            (skill / 'SKILL.md').write_text(f"Covers: {' '.join(sources)} '.agents/skills/{name}/**'\n")
            (skill / 'source.json').write_text(json.dumps({
                'files': {path: ['listed'] for path in sources},
            }))
            for path in sources:
                target = self.repo / path
                target.parent.mkdir(parents=True, exist_ok=True)
                target.write_text(COVERED)
            if name in CHARTS:
                (skill / 'Model.tla').touch()
                (skill / 'chart.mmd').write_text('graph\n')
            if name == 'formal-hold-keys':
                (skill / 'scripts' / 'test_check.py').write_text(HELPER_PY)
        (self.repo / 'README.md').write_text('readme\n')
        self.base = self.commit()

    def change(self, relative):
        """Commits one more line in the file, inside `listed` for a covered one."""
        path = self.repo / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        text = path.read_text() if path.is_file() else ''
        grown = text.replace('fn listed() -> u8 {\n', 'fn listed() -> u8 {\n    step();\n')
        path.write_text(grown if grown != text else text + 'changed\n')
        return self.commit()

    def ran(self, name):
        path = self.repo / '.agents' / 'skills' / name / 'ran.txt'
        return path.read_text() if path.is_file() else ''

    def test_uncovered_pull_request_skips_checkers(self):
        for relative in ('README.md', 'crates/thalvi-desktop/src/hold.rs.extra'):
            with self.subTest(relative=relative):
                head = self.change(relative)
                result = self.invoke('pull_request', scope='all', base=self.base, head=head)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('checkers not run', result.stdout)
                for name in SKILLS:
                    self.assertEqual(self.ran(name), '')
                self.base = head

    def test_pull_request_excludes_changes_only_on_the_base_branch(self):
        git(self.repo, 'switch', '-q', '-c', 'topic')
        head = self.change('README.md')
        git(self.repo, 'switch', '-q', 'main')
        hold = self.repo / 'crates/thalvi-desktop/src/hold.rs'
        hold.write_text(hold.read_text() + 'fn added() {}\n')
        source = self.repo / '.agents/skills/formal-hold-keys/source.json'
        source.write_text(json.dumps({'files': {'crates/thalvi-desktop/src/hold.rs': ['listed', 'added']}}))
        base = self.change('crates/thalvi-desktop/src/hold.rs')
        # CI checks out the merge of both branches, whose source.json lists an item HEAD lacks.
        git(self.repo, 'merge', '-q', '--no-edit', 'topic')
        result = self.invoke('pull_request', scope='all', base=base, head=head, plan=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, 'skills=\n')

    def test_covered_pull_request_runs_only_the_matching_checker(self):
        cases = (
            ('crates/thalvi-app/src/runner.rs', 'formal-capture-cancel', 'CHECK\nSELF_TEST\nCHART\nREPLAY\n', 'PASS: fake replay'),
            ('crates/thalvi-desktop/src/capture.rs', 'formal-capture-cancel', 'CHECK\nSELF_TEST\nCHART\nREPLAY\n', 'PASS: fake replay'),
            ('crates/thalvi-app/src/settings.rs', 'formal-config-save', 'CHECK\nSELF_TEST\nCHART\n', None),
            ('crates/thalvi-desktop/src/hold.rs', 'formal-hold-keys', 'CHECK\nSELF_TEST\nHELPER\n', None),
            ('.agents/skills/formal-hold-keys/SKILL.md', 'formal-hold-keys', 'CHECK\nSELF_TEST\nHELPER\n', None),
        )
        for relative, chosen, expected, replay_line in cases:
            with self.subTest(relative=relative):
                for name in SKILLS:
                    ran = self.repo / '.agents' / 'skills' / name / 'ran.txt'
                    if ran.exists():
                        ran.unlink()
                head = self.change(relative)
                base, self.base = self.base, head
                plan = self.invoke('pull_request', scope='all', base=base, head=head, plan=True)
                self.assertEqual(plan.returncode, 0, plan.stderr)
                self.assertEqual(plan.stdout, f'skills={chosen}\n')
                result = self.invoke('pull_request', scope='all', base=base, head=head)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.ran(chosen), expected)
                if replay_line is not None:
                    self.assertIn(replay_line, result.stdout)
                for name in SKILLS:
                    if name != chosen:
                        self.assertEqual(self.ran(name), '')

    def test_pull_request_plan_rejects_an_unusable_coverage_inventory(self):
        source = self.repo / '.agents' / 'skills' / 'formal-capture-cancel' / 'source.json'
        head = self.change('README.md')
        source.unlink()
        for contents in (None, '{', '{"files": {}}', '{"files": {"crates/thalvi-app/src/runner.rs": {"items": {}}}}'):
            with self.subTest(contents=contents):
                if contents is not None:
                    source.write_text(contents)
                plan = self.invoke('pull_request', base=self.base, head=head, plan=True)
                self.assertEqual(plan.returncode, 1, plan.stdout + plan.stderr)
                self.assertEqual(plan.stdout, '')
                self.assertIn('INVALID .agents/skills/formal-capture-cancel/source.json', plan.stderr)

    def test_unusable_pull_request_runs_every_checker(self):
        cases = (
            ('', self.base),
            (self.base, ''),
            (self.base, 'deadbeef'),
            ('not-a-commit', self.base),
        )
        for base, head in cases:
            with self.subTest(base=base, head=head):
                for name in SKILLS:
                    ran = self.repo / '.agents' / 'skills' / name / 'ran.txt'
                    if ran.exists():
                        ran.unlink()
                result = self.invoke('pull_request', scope='all', base=base, head=head)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('PR comparison is unusable', result.stderr)
                self.assertIn('every formal skill runs', self.summary.read_text(encoding='utf-8'))
                for name in SKILLS:
                    self.assertIn('CHECK\n', self.ran(name))

    def test_scope_all_runs_every_checker_for_heavy_events(self):
        for event in ('', 'push', 'schedule', 'workflow_dispatch', 'workflow_call'):
            with self.subTest(event=event or 'local'):
                for name in SKILLS:
                    ran = self.repo / '.agents' / 'skills' / name / 'ran.txt'
                    if ran.exists():
                        ran.unlink()
                result = self.invoke(event, scope='all')
                self.assertEqual(result.returncode, 0, result.stderr)
                for name in SKILLS:
                    self.assertIn('CHECK\n', self.ran(name))
                plan = self.invoke(event, scope='all', plan=True)
                self.assertEqual(plan.returncode, 0, plan.stderr)
                self.assertEqual(plan.stdout, f'skills={ALL}\n')

    def test_scoped_heavy_skips_checkers(self):
        for event, scope in (
            ('workflow_dispatch', 'thalvi-desktop'),
            ('push', 'desktop-ui'),
            ('schedule', 'thalvi-app'),
            ('workflow_call', 'thalvi-desktop'),
        ):
            with self.subTest(event=event, scope=scope):
                result = self.invoke(event, scope=scope)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertIn('checkers not run', result.stdout)
                for name in SKILLS:
                    self.assertEqual(self.ran(name), '')

    def test_a_failing_checker_self_test_helper_or_replay_fails_the_run_and_stops_there(self):
        cases = (
            ('crates/thalvi-app/src/settings.rs', {'FORMAL_FAKE_EXIT_CHECK': '6', 'FORMAL_FAKE_EXIT_SELF_TEST': '5'}, 6, 'formal-config-save', 'CHECK\n'),
            ('crates/thalvi-app/src/runner.rs', {'FORMAL_FAKE_EXIT_SELF_TEST': '5'}, 5, 'formal-capture-cancel', 'CHECK\nSELF_TEST\n'),
            ('crates/thalvi-desktop/src/hold.rs', {'FORMAL_FAKE_EXIT_HELPER': '7'}, 7, 'formal-hold-keys', 'CHECK\nSELF_TEST\nHELPER\n'),
            ('crates/thalvi-app/src/runner.rs', {'FORMAL_FAKE_EXIT_REPLAY': '2'}, 2, 'formal-capture-cancel', 'CHECK\nSELF_TEST\nCHART\nREPLAY\n'),
        )
        for relative, extra, code, chosen, expected in cases:
            with self.subTest(relative=relative):
                head = self.change(relative)
                result = self.invoke('pull_request', scope='all', base=self.base, head=head, extra=extra)
                self.assertEqual(result.returncode, code, result.stderr)
                self.assertEqual(self.ran(chosen), expected)
                self.base = head
                (self.repo / '.agents' / 'skills' / chosen / 'ran.txt').unlink()

    def test_a_stale_chart_fails_and_leaves_chart_mmd_unchanged_and_a_missing_one_fails(self):
        chart = self.repo / '.agents' / 'skills' / 'formal-config-save' / 'chart.mmd'
        original = chart.read_bytes()
        head = self.change('crates/thalvi-app/src/settings.rs')
        result = self.invoke(
            'pull_request', scope='all', base=self.base, head=head,
            extra={'FORMAL_FAKE_STALE': '1'},
        )
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('STALE CHART formal-config-save', result.stderr)
        self.assertEqual(chart.read_bytes(), original)

        chart.unlink()
        again = self.change('crates/thalvi-app/src/settings.rs')
        result = self.invoke('pull_request', scope='all', base=head, head=again)
        self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
        self.assertIn('STALE CHART formal-config-save', result.stderr)
        self.assertFalse(chart.exists())

    def test_git_redirect_cannot_force_every_checker(self):
        head = self.change('README.md')
        other = Path(self.temp.name) / 'other'
        other.mkdir()
        git(other, 'init', '-q')
        result = self.invoke(
            'pull_request', scope='all', base=self.base, head=head,
            extra={
                'GIT_DIR': str(other / '.git'),
                'GIT_WORK_TREE': str(other),
                'GIT_INDEX_FILE': str(other / 'index'),
                'GIT_OBJECT_DIRECTORY': str(other / 'objects'),
                'GIT_ALTERNATE_OBJECT_DIRECTORIES': str(other / 'alt'),
            },
        )
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('unusable', result.stderr)
        for name in SKILLS:
            self.assertEqual(self.ran(name), '')


class ListedItems(Checkout):
    def setUp(self):
        super().setUp()
        self.skill = self.repo / '.agents' / 'skills' / 'formal-demo'
        (self.skill / 'scripts').mkdir(parents=True)
        (self.skill / 'scripts' / 'check.py').write_text(CHECK_PY)
        (self.skill / 'SKILL.md').write_text(f"Covers: {FILE} '.agents/skills/formal-demo/**'\n")
        (self.skill / 'source.json').write_text(json.dumps({'files': {FILE: NAMES}}))
        (self.repo / 'crates').mkdir()
        (self.repo / FILE).write_text(SOURCE)
        self.base = self.commit()

    def compare(self, source):
        (self.repo / FILE).write_text(source)
        return self.invoke('pull_request', base=self.base, head=self.commit())

    def assert_runs(self, result, path, names):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('running formal-demo', result.stdout)
        shown = ', '.join(f'`{name}`' for name in names)
        summary = self.summary.read_text(encoding='utf-8')
        self.assertIn('`formal-demo` runs', summary)
        self.assertEqual([line for line in summary.splitlines() if line.startswith('  ')], [f'  - `{path}`: {shown}'])
        self.summary.unlink()

    def assert_skips(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('checkers not run', result.stdout)
        self.assertFalse(self.summary.exists())

    def test_a_changed_listed_item_runs_the_model_and_is_named_in_the_summary(self):
        cases = (
            ('LIMIT', 'const LIMIT: u32 = 3;', 'const LIMIT: u32 = 4;', ['LIMIT']),
            ('CODES', '    ("b", 2),\n', '    ("b", 3),\n', ['CODES']),
            ('Key', '    a: u8,\n', '    a: u16,\n', ['Key']),
            ('Mode', '    B,\n', '    B,\n    C,\n', ['Mode']),
            ('free', '    3\n}\n', '    33\n}\n', ['free']),
            ('Engine::run', '        1\n', '        11\n', ['Engine::run']),
            ('Frames::next', '        2\n', '        22\n', ['Frames::next']),
            ('Source::next', 'fn next(&mut self) -> u8;', 'fn next(&mut self) -> u16;', ['Source', 'Source::next']),
            ('doc comment', '/// A key.\n', '/// The key.\n', ['Key']),
            ('attribute', '#[derive(Debug)]', '#[derive(Debug, Clone)]', ['Key']),
        )
        for label, old, new, expected in cases:
            with self.subTest(label):
                self.assert_runs(self.compare(replaced(SOURCE, old, new)), FILE, expected)

    def test_edits_outside_the_listed_items_run_nothing(self):
        cases = (
            ('another function', '{ 5 }', '{ 55 }'),
            ('the test module', '    fn works() {}\n', '    fn works() {\n        assert!(true);\n    }\n'),
            ('a test-only item of the same name', 'fn free() -> u8 { 99 }', 'fn free() -> u8 { 98 }'),
            ('a comment between items', 'use std::fmt;\n', 'use std::fmt;\n\n// note\n'),
            ('trailing whitespace', '        1\n', '        1   \n'),
        )
        for label, old, new in cases:
            with self.subTest(label):
                self.assert_skips(self.compare(replaced(SOURCE, old, new)))

    def test_a_listed_item_moved_within_its_file_runs_nothing(self):
        without = replaced(SOURCE, FREE, '')
        cases = (
            ('to the end of the file', without + FREE),
            ('into an inline module', without + 'mod inner {\n' + textwrap.indent(FREE, '    ') + '}\n'),
        )
        for label, moved in cases:
            with self.subTest(label):
                self.assert_skips(self.compare(moved))

    def test_a_listed_item_the_checkout_lacks_fails_every_event_with_its_name(self):
        cases = (
            ('renamed', replaced(SOURCE, 'fn other()', 'fn another()'), f'{FILE} has no other'),
            ('deleted', replaced(SOURCE, 'fn other() -> u8 { 4 }\n', ''), f'{FILE} has no other'),
            ('only in tests', replaced(SOURCE, FREE, ''), f'{FILE} has no free'),
            ('unparseable', SOURCE + 'fn broken() {\n', f'UNREADABLE .agents/skills/formal-demo: {FILE}'),
            ('file deleted', None, f'UNREADABLE .agents/skills/formal-demo: {FILE}'),
        )
        for label, source, phrase in cases:
            with self.subTest(label):
                if source is None:
                    (self.repo / FILE).unlink()
                else:
                    (self.repo / FILE).write_text(source)
                head = self.commit()
                for event in ('pull_request', 'push'):
                    result = self.invoke(event, base=self.base, head=head)
                    self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                    self.assertIn(phrase, result.stderr)
                    self.assertFalse((self.skill / 'ran.txt').exists())

    def test_a_renamed_item_runs_the_model_once_source_json_follows(self):
        names = ['another' if name == 'other' else name for name in NAMES]
        (self.skill / 'source.json').write_text(json.dumps({'files': {FILE: names}}))
        result = self.compare(replaced(SOURCE, 'fn other()', 'fn another()'))
        self.assertEqual(result.returncode, 0, result.stderr)
        summary = self.summary.read_text(encoding='utf-8')
        self.assertIn('  - `.agents/skills/formal-demo/`: `source.json`\n', summary)
        self.assertIn(f'  - `{FILE}`: `another`\n', summary)

    def test_a_changed_model_runs_it(self):
        (self.skill / 'harness.rs').write_text('fn main() {}\n')
        self.assert_runs(self.compare(SOURCE), '.agents/skills/formal-demo/', ['harness.rs'])

    def test_a_base_that_does_not_parse_runs_every_model(self):
        (self.repo / FILE).write_text(SOURCE + 'fn broken() {\n')
        self.base = self.commit()
        result = self.compare(SOURCE)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('running formal-demo', result.stdout)
        self.assertIn('PR comparison is unusable', self.summary.read_text(encoding='utf-8'))

    def test_covers_must_match_source_json(self):
        own_glob = "'.agents/skills/formal-demo/**'"
        cases = (
            (f'Covers: {FILE} {own_glob}\n', True),
            (f'Covers: {own_glob}\n', False),
            (f'Covers: {FILE} crates/b.rs {own_glob}\n', False),
            (f'Covers: {FILE}\n', False),
        )
        for contents, matches in cases:
            with self.subTest(contents=contents):
                (self.skill / 'SKILL.md').write_text(contents)
                result = self.invoke('push', plan=True)
                self.assertEqual(result.returncode, 0 if matches else 1, result.stderr)
                self.assertEqual('COVERS DRIFT' in result.stderr, not matches)


if __name__ == '__main__':
    unittest.main()
