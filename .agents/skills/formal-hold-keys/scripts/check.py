#!/usr/bin/env python3
"""Run the hold keys' bounded exhaustive check against a snapshot of the real code."""
import argparse
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time

SKILL = Path(__file__).resolve().parents[1]
ROOT = SKILL.parents[2]
CACHE = (Path(os.environ.get('XDG_CACHE_HOME', Path.home() / '.cache')) / 'thalvi-formal').resolve()
HOLD = 'crates/thalvi-desktop/src/hold.rs'
PROPERTIES = ('EachPressCountedOnce', 'HoldFollowsItsKey', 'FreeKeyStartsCapture', 'ChordNeverHolds',
              'PasteFollowsItsKey')
# Each mutation puts back one way `hold.rs` broke or could break, and the property it must break.
MUTATIONS = {
    'NoOvertakeCredit': ('            } else if phase == KeyPhase::Down {\n                KeyPhase::Up\n            } else {\n                KeyPhase::Overtaken(Instant::now())\n            },\n        );\n',
                        '            } else {\n                KeyPhase::Up\n            },\n        );\n', 'HoldFollowsItsKey'),
    'NoOtherKeyGuard': ('        // One Hold at a time: another Hold key means nothing until its own key is up.\n        if state.hold.is_some() && state.hold_row != Some(row) {\n            return false;\n        }\n',
                        '', 'HoldFollowsItsKey'),
    'UncountedLoss': ('                self.lost += 1;\n                continue;\n',
                        '                continue;\n', 'EachPressCountedOnce'),
    'ForgetIgnoredKey': ("        // Every key follows its own events, even while another key's Hold ignores them.\n        state.phases.insert(\n            row,\n            if down {\n                if overtaken {\n                    KeyPhase::Up\n                } else {\n                    KeyPhase::Down\n                }\n            } else if phase == KeyPhase::Down {\n                KeyPhase::Up\n            } else {\n                KeyPhase::Overtaken(Instant::now())\n            },\n        );\n        if mode != KeyMode::Hold {\n            // Only the paste-last key acts on its release; no other of these modes looks at it.\n            let pastes = action == Action::PasteLast;\n            if !down {\n                let pressed = |press: &&Impulse| press.row == row && press.action == action;\n                let Some(press) = state.log.iter().rfind(pressed).filter(|_| pastes) else {\n                    return false;\n                };\n                press.release.release();\n                return true;\n            }\n            state.presses += 1;\n            let release = Cutoff::default();\n            if pastes && overtaken {\n                release.release();\n            }\n            state.push(Impulse {\n                number: state.presses,\n                row,\n                action,\n                mode,\n                at: Order::next(),\n                release,\n                since,\n            });\n            return true;\n        }\n        // One Hold at a time: another Hold key means nothing until its own key is up.\n        if state.hold.is_some() && state.hold_row != Some(row) {\n            return false;\n        }\n",
                        "        // One Hold at a time: another Hold key means nothing until its own key is up.\n        if state.hold.is_some() && state.hold_row != Some(row) {\n            return false;\n        }\n        // Every key follows its own events, even while another key's Hold ignores them.\n        state.phases.insert(\n            row,\n            if down {\n                if overtaken {\n                    KeyPhase::Up\n                } else {\n                    KeyPhase::Down\n                }\n            } else if phase == KeyPhase::Down {\n                KeyPhase::Up\n            } else {\n                KeyPhase::Overtaken(Instant::now())\n            },\n        );\n        if mode != KeyMode::Hold {\n            // Only the paste-last key acts on its release; no other of these modes looks at it.\n            let pastes = action == Action::PasteLast;\n            if !down {\n                let pressed = |press: &&Impulse| press.row == row && press.action == action;\n                let Some(press) = state.log.iter().rfind(pressed).filter(|_| pastes) else {\n                    return false;\n                };\n                press.release.release();\n                return true;\n            }\n            state.presses += 1;\n            let release = Cutoff::default();\n            if pastes && overtaken {\n                release.release();\n            }\n            state.push(Impulse {\n                number: state.presses,\n                row,\n                action,\n                mode,\n                at: Order::next(),\n                release,\n                since,\n            });\n            return true;\n        }\n", 'FreeKeyStartsCapture'),
    'ChordIgnored': ('                state.altgr.insert(row, AltGrWait::Chord);\n',
                        '', 'ChordNeverHolds'),
    'StaleWaitConfirms': ('            if current != wait {\n                return false;\n            }\n',
                        '', 'ChordNeverHolds'),
    'ReleaseCreditsWaiting': ('                AltGrWait::Idle | AltGrWait::Holding => {\n                    Self::step(state, row, bind.action, bind.mode, false, None)\n                }\n                AltGrWait::Waiting { .. } | AltGrWait::Chord => false,\n',
                        '                AltGrWait::Idle\n                | AltGrWait::Holding\n                | AltGrWait::Waiting { .. }\n                | AltGrWait::Chord => {\n                    Self::step(state, row, bind.action, bind.mode, false, None)\n                }\n', 'FreeKeyStartsCapture'),
    'PasteReleaseIgnored': ('                press.release.release();\n                return true;\n',
                        '                let _ = press;\n                return true;\n', 'PasteFollowsItsKey'),
    'PasteOvertakeForgotten': ('            if pastes && overtaken {\n                release.release();\n            }\n',
                        '            let _ = overtaken;\n', 'PasteFollowsItsKey'),
}


def source_check():
    if CACHE.is_relative_to(ROOT):
        raise RuntimeError('XDG_CACHE_HOME must point outside the repository')
    drift = subprocess.run(
        [sys.executable, str(ROOT / '.github/scripts/formal-source-hashes.py'), '--skill', SKILL.name],
        capture_output=True, text=True,
    )
    if drift.returncode != 0:
        raise RuntimeError('SOURCE DRIFT: read the skill, update the harness from the changed items, '
                           'then update source.json:\n' + drift.stderr.strip())


def apply_mutation(root, original, mutation):
    """Writes one mutation of hold.rs into `root` with a strictly newer mtime so Cargo rebuilds."""
    old, new, _ = MUTATIONS[mutation]
    if original.count(old) != 1:
        raise RuntimeError(f'mutation {mutation} no longer matches {HOLD}; update it from the code')
    target = root / HOLD
    previous = target.stat().st_mtime if target.exists() else 0.0
    target.write_text(original.replace(old, new))
    stamp = max(time.time(), previous + 2.0)
    os.utime(target, (stamp, stamp))


def snapshot(evidence, label, mutation=None):
    """Copies the tracked crates and the harness into a new directory, mutated if asked."""
    root = evidence / label
    root.mkdir()
    # .cargo/config.toml carries the workspace's rustflags; without them no cached dependency matches.
    for name in ('Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml'):
        (root / name).parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / name, root / name)
    tracked = subprocess.check_output(['git', 'ls-files', '-z', 'crates'], cwd=ROOT).decode().split('\0')
    for relative in filter(None, tracked):
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(ROOT / relative, target)
    if mutation:
        apply_mutation(root, (root / HOLD).read_text(), mutation)
    shutil.copyfile(SKILL / 'harness.rs', root / 'crates/thalvi-desktop/tests/formal_hold_keys.rs')
    return root


def run(evidence, label, mutation=None, workspace=None, original_hold=None):
    """Runs the harness once; returns the broken properties."""
    if workspace is None:
        root = snapshot(evidence, label, mutation)
        log_path = root / 'harness.txt'
    else:
        root = workspace
        log_path = evidence / f'{label}.txt'
        if mutation:
            apply_mutation(root, original_hold, mutation)
    environment = os.environ.copy()
    environment['TMPDIR'] = str(evidence)
    environment.setdefault('CARGO_TARGET_DIR', str(CACHE / 'hold-keys-target'))
    command = ['cargo', 'test', '--offline', '--locked', '-p', 'thalvi-desktop',
               '--test', 'formal_hold_keys', '--', '--nocapture']
    with log_path.open('w') as log:
        done = subprocess.run(command, cwd=root, env=environment, stdout=log, stderr=subprocess.STDOUT,
                              timeout=600, check=False)
    output = log_path.read_text()
    broken = re.findall(r'^COUNTEREXAMPLE (\w+)$', output, re.M)
    holds = re.findall(r'^HOLDS (\w+)$', output, re.M)
    if sorted(broken + holds) != sorted(PROPERTIES):
        raise RuntimeError(f'the harness did not report every property; read {log_path}')
    if done.returncode != (101 if broken else 0):
        raise RuntimeError(f'harness exit {done.returncode} contradicts its properties; read {log_path}')
    count = re.search(r'^SCENARIOS (\d+)$', output, re.M)
    if count is None or int(count.group(1)) == 0:
        raise RuntimeError(f'the harness did not run any scenarios; read {log_path}')
    scenarios = count.group(1)
    print(f'{label}: {scenarios} scenarios; '
          + ('COUNTEREXAMPLE ' + ' '.join(broken) if broken else 'PASS')
          + f' ({log_path})', flush=True)
    for block in re.findall(r'^COUNTEREXAMPLE \w+\n(?:.+\n)+?=> .+$', output, re.M):
        print(block, flush=True)
    return broken


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--self-test', action='store_true',
                        help='check that each mutation of hold.rs breaks its property')
    args = parser.parse_args()
    source_check()
    evidence = Path(tempfile.mkdtemp(prefix='thalvi-formal-hold-', dir='/var/tmp'))
    print(f'EVIDENCE={evidence}', flush=True)
    if args.self_test:
        workspace = snapshot(evidence, 'workspace')
        original_hold = (workspace / HOLD).read_text()
        try:
            for mutation, (_, _, property_name) in MUTATIONS.items():
                if property_name not in run(evidence, mutation, mutation, workspace=workspace, original_hold=original_hold):
                    raise RuntimeError(f'{mutation} should break {property_name}')
        finally:
            (workspace / HOLD).write_text(original_hold)
        print('SELF-TEST PASS: every mutation broke its property. '
              'Run without --self-test for the verdict on the real code.')
        return 0
    broken = run(evidence, 'faithful')
    print(f'FAIL: {", ".join(broken)} broken on the real code; replay with SKILL.md.' if broken
          else 'PASS: every property holds for every sequence within the bounds; see SKILL.md.')
    return 1 if broken else 0


if __name__ == '__main__':
    try:
        sys.exit(main())
    except (RuntimeError, OSError, subprocess.TimeoutExpired) as error:
        print(f'BLOCKED: {error}', file=sys.stderr)
        sys.exit(2)
