#!/usr/bin/env python3
"""Run the real engine and source-extracted runner against an event-gated fake close."""
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

sys.dont_write_bytecode = True
from check import CACHE, ROOT, SKILL, source_check


class Source:
    """A runner file's text, whose cut markers name the file when one has moved."""

    def __init__(self, name, text):
        self.name, self.text = name, text

    def __getitem__(self, span):
        return self.text[span]

    def index(self, marker):
        try:
            return self.text.index(marker)
        except ValueError:
            raise RuntimeError(f'{self.name} no longer contains {marker!r}: the replay cannot cut its source')


def runner_source(name):
    """A runner file's text without `pub(super)`, which the generated test's crate root cannot compile."""
    path = ROOT / 'crates/thalvi-app/src' / ('runner.rs' if name == 'runner.rs' else f'runner/{name}')
    return Source(name, path.read_text().replace('pub(super) ', ''))


def last_item(source, start):
    """The text from `start` to the end of the file, closed by the blank line that separated it from the next item."""
    return source[source.index(start):].rstrip('\n') + '\n\n'


def main():
    source_check()
    evidence = Path(tempfile.mkdtemp(prefix='thalvi-cancel-repro-', dir=os.environ.get('TMPDIR', '/var/tmp')))
    snapshot = evidence / 'source'
    snapshot.mkdir()
    for name in ('Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml'):
        shutil.copyfile(ROOT / name, snapshot / name)
    tracked = subprocess.check_output(['git', 'ls-files', '-z', 'crates'], cwd=ROOT).decode().split('\0')
    mapped = json.loads((SKILL / 'source.json').read_text())['files']
    for relative in sorted(set(filter(None, tracked)) | set(mapped)):
        source = ROOT / relative
        if not source.exists():
            if relative in mapped:
                raise RuntimeError(f'source.json lists {relative}, but that file does not exist')
            continue
        target = snapshot / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(source, target)
    runner, run, apply, settle, requests = (
        runner_source(name) for name in ('runner.rs', 'run.rs', 'apply.rs', 'settle.rs', 'requests.rs')
    )
    pieces = [
        runner[runner.index('#[derive(Debug)]\npub enum Control'):runner.index('/// The saved microphone choice')],
        settle[settle.index('/// What becomes of a finished capture'):settle.index("/// Adds what the hold key's ignored")],
        runner[runner.index('/// The presses of the hold key since'):runner.index('fn report_refusal')]
        + last_item(settle, '/// Runs `delivery`'),
        requests[requests.index('#[derive(Default)]\nstruct Requests'):requests.index('/// Runs `capture`')],
        last_item(requests, 'async fn drive<O>'),
        last_item(apply, 'fn retunes_only(')
        + run[run.index('/// Answers a request to stop'):run.index('/// How long to wait before reopening')],
    ]
    template = (SKILL / 'scripts/repro.rs').read_text()
    test = template.replace('// INSERT_RUNNER_SOURCE', '\n'.join(pieces))
    reload = apply[apply.index('    async fn apply_engine('):apply.index('    /// Closes the microphone and replaces')]
    refusal = run[run.index('    fn refuse_unheard('):run.index('    /// Says that `count` presses of')]
    test = test.replace('// INSERT_RELOAD_SOURCE', reload + refusal)
    (snapshot / 'crates/thalvi-desktop/tests/formal_cancel_repro.rs').write_text(test)
    environment = os.environ.copy()
    environment['TMPDIR'] = str(evidence)
    environment.setdefault('CARGO_TARGET_DIR', str(CACHE / 'repro-target'))
    print(f'EVIDENCE={evidence}', flush=True)
    command = ['cargo', 'test', '--offline', '--locked', '-p', 'thalvi-desktop',
               '--test', 'formal_cancel_repro', '--', '--nocapture']
    with (evidence / 'repro.txt').open('w') as log:
        done = subprocess.run(command, cwd=snapshot, env=environment,
                              stdout=log, stderr=subprocess.STDOUT, timeout=300, check=False)
    output = (evidence / 'repro.txt').read_text()
    if done.returncode == 0:
        print('PASS: no delivery after Cancel; shutdown and settings-reload presses are reported')
        return 0
    if any(marker in output for marker in (
        'CANCEL_REACHED_DELIVERY', 'PRESS_DURING_CLOSE_SILENTLY_DROPPED', 'RELOAD_PRESS_SILENTLY_DROPPED', 'HANDOFF_PRESS_SILENTLY_DROPPED',
    )):
        print('FINDING: the real-code replay violated cancellation or hold feedback.')
        print(f'Read {evidence / "repro.txt"}')
        return 1
    print(f'BLOCKED: replay did not reach its assertion; read {evidence / "repro.txt"}')
    return 2


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (RuntimeError, OSError, ValueError, subprocess.TimeoutExpired) as error:
        print(f'BLOCKED: {error}', file=sys.stderr)
        sys.exit(2)
