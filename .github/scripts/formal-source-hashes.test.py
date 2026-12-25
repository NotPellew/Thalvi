#!/usr/bin/env python3
"""A formal skill's mapped items must match their recorded hashes, and nothing else may matter."""
import json
import re
import subprocess
import tempfile
import textwrap
import unittest
from pathlib import Path

SCRIPT = Path(__file__).resolve().parent / 'formal-source-hashes.py'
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


class MappedItems(unittest.TestCase):
    def setUp(self):
        self.temp = tempfile.TemporaryDirectory()
        self.repo = Path(self.temp.name)
        (self.repo / 'crates').mkdir()
        self.write(SOURCE)
        self.skill('formal-demo', NAMES)

    def tearDown(self):
        self.temp.cleanup()

    def write(self, source, relative=FILE):
        (self.repo / relative).write_text(source)

    def read(self, relative=FILE):
        return (self.repo / relative).read_text()

    def skill(self, name, names, relative=FILE, record=True):
        directory = self.repo / '.agents' / 'skills' / name
        directory.mkdir(parents=True, exist_ok=True)
        (directory / 'source.json').write_text(json.dumps({'files': {relative: {'items': dict.fromkeys(names, '')}}}))
        if record:
            self.run_script('--update', name)

    def source_json(self, name='formal-demo'):
        return self.repo / '.agents' / 'skills' / name / 'source.json'

    def run_script(self, *args):
        return subprocess.run(
            ['python3', str(SCRIPT), '--root', str(self.repo), *args], capture_output=True, text=True,
        )

    def drifted(self, result):
        return re.findall(rf'SOURCE DRIFT \S+: {FILE} (\S+) changed', result.stderr)

    def assert_passes(self, result):
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('PASS: mapped items match for', result.stdout)

    def assert_fails(self, result, phrase):
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(phrase, result.stderr)
        self.assertNotIn('PASS', result.stdout)

    def test_a_valid_map_passes(self):
        result = self.run_script()
        self.assert_passes(result)
        self.assertIn('for 1 formal skills', result.stdout)

    def test_an_edit_inside_a_mapped_item_fails_naming_only_that_item(self):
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
                self.write(replaced(SOURCE, old, new))
                result = self.run_script()
                self.assert_fails(result, 'SOURCE DRIFT')
                self.assertEqual(sorted(self.drifted(result)), sorted(expected), result.stderr)
                self.assertIn('.agents/skills/formal-demo/SKILL.md', result.stderr)
        self.write(SOURCE)
        self.assert_passes(self.run_script())

    def test_edits_outside_the_mapped_items_pass(self):
        cases = (
            ('another function', '{ 5 }', '{ 55 }'),
            ('the test module', '    fn works() {}\n', '    fn works() {\n        assert!(true);\n    }\n'),
            ('a test-only item of the same name', 'fn free() -> u8 { 99 }', 'fn free() -> u8 { 98 }'),
            ('a comment between items', 'use std::fmt;\n', 'use std::fmt;\n\n// note\n'),
            ('trailing whitespace', '        1\n', '        1   \n'),
        )
        for label, old, new in cases:
            with self.subTest(label):
                self.write(replaced(SOURCE, old, new))
                self.assert_passes(self.run_script())

    def test_a_moved_mapped_item_passes(self):
        without = replaced(SOURCE, FREE, '')
        cases = (
            ('to the end of the file', without + FREE),
            ('into an inline module', without + 'mod inner {\n' + textwrap.indent(FREE, '    ') + '}\n'),
        )
        for label, moved in cases:
            with self.subTest(label):
                self.write(moved)
                self.assert_passes(self.run_script())

    def test_a_missing_or_ambiguous_item_fails_with_its_name(self):
        cases = (
            ('removed', replaced(SOURCE, 'fn other() -> u8 { 4 }\n', ''), 'other is missing'),
            ('only in tests', replaced(SOURCE, FREE, ''), 'free is missing'),
            ('twice at file level', SOURCE + 'fn other() -> u8 { 5 }\n', 'other is ambiguous (2 matches)'),
            ('twice in impls', SOURCE + 'impl Engine {\n    fn run(&self) {}\n}\n', 'Engine::run is ambiguous (2 matches)'),
            ('twice as a type', SOURCE + 'struct Key;\n', 'Key is ambiguous (2 matches)'),
        )
        for label, source, phrase in cases:
            with self.subTest(label):
                self.write(source)
                self.assert_fails(self.run_script(), phrase)

    def test_a_missing_file_fails(self):
        (self.repo / FILE).unlink()
        self.assert_fails(self.run_script(), f'{FILE} is missing')

    def test_unparseable_rust_is_invalid(self):
        self.write(SOURCE + 'fn broken() {\n')
        self.assert_fails(self.run_script(), f'INVALID .agents/skills/formal-demo: {FILE}')

    def test_skill_checks_only_the_named_skill(self):
        self.skill('formal-other', ['spare'])
        self.write(replaced(SOURCE, '{ 5 }', '{ 55 }'))
        self.assert_fails(self.run_script(), 'SOURCE DRIFT .agents/skills/formal-other')
        self.assert_passes(self.run_script('--skill', 'formal-demo'))
        self.assert_fails(self.run_script('--skill', 'formal-other'), 'SOURCE DRIFT')

    def test_update_rewrites_exactly_the_changed_hashes(self):
        before = json.loads(self.source_json().read_text())
        self.write(replaced(replaced(SOURCE, '    3\n}\n', '    33\n}\n'), '        1\n', '        11\n'))
        self.assert_fails(self.run_script(), 'SOURCE DRIFT')
        result = self.run_script('--update', 'formal-demo')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(sorted(result.stdout.splitlines()), [f'UPDATED {FILE} Engine::run', f'UPDATED {FILE} free'])
        self.assert_passes(self.run_script())
        text = self.source_json().read_text()
        after = json.loads(text)
        self.assertEqual(text, json.dumps(after, indent=2) + '\n')
        self.assertEqual(list(after), ['files'])
        self.assertEqual(list(after['files'][FILE]), ['items'])
        changed = {
            name for name, hash in after['files'][FILE]['items'].items()
            if hash != before['files'][FILE]['items'][name]
        }
        self.assertEqual(changed, {'Engine::run', 'free'})
        self.assertEqual(list(after['files'][FILE]['items']), NAMES)

    def test_update_fills_an_empty_hash(self):
        self.skill('formal-new', ['other'], record=False)
        result = self.run_script('--update', 'formal-new')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(result.stdout, f'UPDATED {FILE} other\n')
        recorded = json.loads(self.source_json('formal-new').read_text())['files'][FILE]['items']['other']
        self.assertRegex(recorded, r'^[0-9a-f]{64}$')
        self.assert_passes(self.run_script('--skill', 'formal-new'))

    def test_update_writes_nothing_when_an_item_is_missing(self):
        self.write(replaced(replaced(SOURCE, '    3\n}\n', '    33\n}\n'), 'fn other() -> u8 { 4 }\n', ''))
        before = self.source_json().read_bytes()
        result = self.run_script('--update', 'formal-demo')
        self.assert_fails(result, 'other is missing')
        self.assertEqual(result.stdout, '')
        self.assertEqual(self.source_json().read_bytes(), before)

    def test_update_leaves_other_skills_alone(self):
        self.skill('formal-other', ['other'])
        self.write(replaced(SOURCE, '{ 4 }', '{ 44 }'))
        before = self.source_json('formal-other').read_bytes()
        self.assertEqual(self.run_script('--update', 'formal-demo').returncode, 0)
        self.assertEqual(self.source_json('formal-other').read_bytes(), before)

    def test_covers_must_match_source_inventory(self):
        skill_md = self.repo / '.agents' / 'skills' / 'formal-demo' / 'SKILL.md'
        own_glob = "'.agents/skills/formal-demo/**'"
        cases = (
            (f'Covers: {FILE} {own_glob}\n', True),
            (f'Covers: {own_glob}\n', False),
            (f'Covers: {FILE} crates/b.rs {own_glob}\n', False),
            (f'Covers: {FILE}\n', False),
        )
        for contents, matches in cases:
            with self.subTest(contents=contents):
                skill_md.write_text(contents)
                result = self.run_script()
                if matches:
                    self.assert_passes(result)
                else:
                    self.assert_fails(result, 'COVERS DRIFT')


if __name__ == '__main__':
    unittest.main()
