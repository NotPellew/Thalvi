"""Chart view of CaptureCancel.tla: the stage of one capture and whether delivery is admitted."""


def state(variables: dict[str, str]) -> str:
    stage = variables['phase'].strip('"')
    if stage == 'done':
        return 'delivery admitted' if variables['delivered'] == 'TRUE' else 'nothing goes out'
    if stage == 'recording':
        return 'recording [a stop was seen]' if variables['cancelPending'] == 'TRUE' else 'recording audio'
    if stage == 'active':
        if variables['starting'] == 'TRUE':
            return 'recognizer connecting or loading'
        return 'listening [a stop was seen]' if variables['cancelPending'] == 'TRUE' else 'listening'
    if stage == 'finish':
        if variables['ended'] == 'TRUE':
            return 'settling [a stop was seen]'
        return 'settling [a screen lock was seen]' if variables['locked'] == 'TRUE' else 'settling'
    return {
        'pre': 'reading controls queued before the capture',
        'cleaning': 'dictation cleanup before Enter',
        'fault_connect': 'microphone failed, waiting for the recognizer',
        'fault_frames': 'sending queued microphone audio',
        'fault_input_end': 'ending interrupted audio input',
        'fault_final': 'waiting for the last words',
        'ending': 'ending cue plays, recognizer releases',
        'preview': 'waiting for the full text on screen',
        'confirm': 'showing the text for approval',
        'writing': 'explicit write request',
    }[stage]


ACTIONS = {
    'Send': None,
    'DrainOne': 'reads a queued control',
    'PreEmpty': 'no controls left',
    'BeginAudio': 'start recording',
    'AudioReturns': 'release, cancel, or error (± kept clip)',
    'Receive': 'reads a control',
    'Loaded': 'model ready',
    'LoadFailed': 'load fails',
    'Prepare': 'Enter ending needs cleanup',
    'CleanupReturns': 'cleanup returns',
    'ShowSubmit': 'full text is ready to preview',
    'Accept': 'user ends the dictation',
    'ActiveCancelled': 'capture cancelled',
    'AudioFault': 'the microphone failed',
    'FaultConnected': 'recognizer is ready',
    'FaultAudioSent': 'queued audio reached the recognizer',
    'FaultInputEnded': 'finishes recognizer input',
    'FaultReturns': 'recovery finishes',
    'ScreenLocks': 'the screen locks',
    'LockStops': None,
    'CueReturns': None,
    'CloseReturns': 'recognizer released',
    'PreviewReturns': 'preview is shown or unavailable',
    'ConfirmReturns': 'confirmation ends',
    'WritingReturns': 'write request returns',
    'FinishEmpty': 'no controls left',
}
