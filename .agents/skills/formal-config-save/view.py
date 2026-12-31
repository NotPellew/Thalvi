"""Chart view of ConfigSave.tla: who holds the config and how far that save got."""
import re

WRITERS = {'S': 'Settings save', 'A': 'agent settings change', 'L': 'login switch', 'M': 'merge from the sync folder'}
REPLACE = ['rmtmp', 'create', 'write', 'rename']
# Flow(o) in the faithful, serialized design.
FORM = ['lock', 'snap', 'words', *REPLACE, 'apply', 'send', 'unlock']
FLOW = {
    'S': FORM,
    'A': FORM,
    'L': ['lock', 'snap', *REPLACE, 'apply', 'unlock'],
    'M': ['lock', 'snap', 'words', 'apply', 'send', 'unlock'],
}


def by_writer(value: str) -> dict[str, str]:
    return dict(re.findall(r'(\w+) \|-> (\w+)', value))


def state(variables: dict[str, str]) -> str:
    step = {o: int(n) for o, n in by_writer(variables['pc']).items()}
    failed = by_writer(variables['failed'])
    holder = variables['lock'].strip('"')
    if holder == 'nobody':
        if all(step[o] > len(FLOW[o]) or failed[o] == 'TRUE' for o in WRITERS):
            return 'every save returned [both files, app and runner agree]'
        return 'no save in progress'
    who, at = WRITERS[holder], FLOW[holder][step[holder] - 1]
    if at in ('lock', 'snap'):
        return f'{who} has the config to itself'
    if at == 'words':
        return f'{who} replacing words.json'
    if at in REPLACE:
        return f'{who} replacing desktop.json'
    if at == 'apply':
        return f'{who} has its files in place'
    return f'{who} updated the running app'


ACTIONS = {
    'Lock': 'locks the config',
    'Snap': 'merges its change over the config',
    'Words': 'renames the new file over words.json',
    'RmTmp': None,
    'Create': None,
    'Write': None,
    'Rename': 'renames the new file over desktop.json',
    'Refuse': 'puts words.json back and returns an error',
    'PutBack': 'puts both old files back, because a removed key stayed in the keyring',
    'Apply': 'sets the running config',
    'Send': None,
    'Unlock': 'unlocks',
    'Done': None,
}
