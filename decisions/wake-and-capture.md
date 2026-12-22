# Wake and capture

Starting and ending a capture: wake words, hold keys, cues and silence.

- **One wake head, endings select the capture route.** Whole-text `open_url` and `focus_app` phrases and `open <host>` run as tasks without an ending.
  Why: conversations and Discord left Thalvi, and a complete command needs no ending.
  Rejected: keeping a saved conversation head unused.
- **Wake context.** Every wake head takes 16 embedding frames. Why: this
  supports first-frame inference with upstream startup and reset history.
  Rejected: longer contexts that need additional warm-up history.
- **Quiet wake floor.** A wake whose last 1.28 s (the head's 16 frames) peaked below 1,500 as a
  sample magnitude starts nothing and is recorded as `desktop_wake_refused`. Why: heads score speech
  alike at any volume; RMS never separated real from false wakes.
  Rejected: RMS, a floor per microphone (revisit if a quieter one appears), the last few frames.
- **Wake heads chosen by name or path, downloaded pinned.** Each head is a catalog
  name or a local `.onnx` path with its own threshold; catalog files download on first
  use into the user data directory and must match their SHA-256. Why: users change a
  phrase without a rebuild, and we never re-host CC BY-NC-SA heads. Rejected: bundled models.
- **Capture starts after the wake cue.** Dictation plays the wake cue at once and sends
  only later speech, buffered while the recognizer connects; confirmations wait for ready,
  then the cue. Why: wake audio leaked the phrase into live transcripts even with
  stripping. Rejected: pre-wake audio, cutting it at the wake, and stripping the phrase.
- **Silence commits capture.** Paste waits 0.7 s of speech silence, submit and tasks 2.5 s by default (0 to 5 s each); a final arms an ending and holds audio back; a partial arms it after 240 ms quiet and keeps audio flowing so a final can settle it; "never mind" acts alike, "scratch that" only from finals.
  Recognized speech cancels an ending, and local speech pauses it. A submit or task also waits for an on-device model to decode 2 s past later speech (a lone word shows up to 1.76 s late); a server cannot say how far it is. Submit confirms its target, and a whole-text command waits the task pause. Buffered Paste and Write use the pre-upload pause; buffered Submit and Task start theirs after the upload final, with local speech pausing the countdown and user controls still able to cancel. A Task ending whose text is no task pastes the whole capture, phrase included, after the task pause.
  Why: paste is undoable, submit and tasks reach others; realtime servers sent no final during the pause. Rejected: one fixed pause, a second spoken yes,
  a local ending spotter (#806), server-side endpointing only.
- **Musical earcons.** Five switchable cues share one output stream, paused between cues and rebuilt on device change or error; the mic drops frames only during playback, except a hold's start cue. Accepted delivery waits for final text while its cue keeps playing; submit and task pauses and confirmation stay.
  Why: distinct contours explain capture state, opening output delays cues, and an undoable paste need not wait for sound. Rejected: running silence, one beep for every state, a post-delivery cue, muting a hold's start cue.
- **Silent microphone.** 2.9 s without audio after its first replaces it. Why: ALSA hides a PipeWire restart (#1177).
- **Keybind modes.** Each row binds one unique key. Dictate and Write support four modes. Hold runs while pressed, Toggle starts or ends, Start only starts and Stop only ends. An action needs a way to start and end. Only a key or `cancel` ends a key capture, and delivery uses the action that started it. Immediate text captures retain 480 ms of pre-roll.
  Hyprland installs `bindrti` for Hold release and press binds for other modes through `hyprctl`, restoring them on reload and removing them on quit. Windows consumes matched key events, with the AltGr exception below.
  Why: plain Hyprland release binds lose events when other keys are held, `RegisterHotKey` cannot see release, and binds in user config go stale if the executable moves.
  Rejected: one mode per action, spoken endings, start-only rows without a stop key, Ctrl+Z/Y, generated or hand-written user binds, a modifier checklist.
- **Record audio is a default Hold key.** The defaults are Dictate and Record audio (F9 and F10, Alt+Z and Alt+X); Write has none. Keep only microphone frames published during the hold. Release copies a temporary WAV and [pastes it](delivery.md). Cancel discards it. A loaded on-device stream may preview words in the overlay only. Skip dictation history and recording logs.
  Why: recording is wanted by default; opting out is a switch or removing the key. Rejected: no default audio key, pre-roll that includes private speech, submitting on release.
- **Audio-only preview.** With a Record audio key, overlay and draft enabled, reuse the active local transducer. For server or Whisper, warm the first configured catalog transducer with complete CPU files in the background. Overlay/draft toggles start or drop it as a retune, no rebuild.
  Preview only if ready at key-down; drop on release, cancellation, failure or lag. Only original PCM reaches the clipboard.
  Why: recording must work offline without waiting for a model; preview text is screen-only. Rejected: connecting to a speech server, downloading a preview model or waiting for a final transcription.
- **Wake words are a switch apart from listening.** `wake.enabled` (stored only when off) turns spoken activation off while listening stays on: the engine skips the wake model and the hold keys work, the switch applies as a retune with no rebuild, and keyboard-only is its own status (`keyboardOnly`, tray icon and `state` word `keyboard`). Why: pausing also refuses the hold keys, and a user who wants only the keyboard has no other way to stop wake words from starting captures. Rejected: pausing as the way to turn wake words off, unloading the wake model.
- **AltGr alone may be a keybind key on Windows.** `AltRight` bound alone in any mode works; AltGr with another key is a chord that types, so the hook starts the keybind only after 0.2 s alone, keeping the audio from the press. Why: AltGr types characters on layouts that have it, and a swallowed AltGr would break typing. Reversible: a capture started by AltGr and a second key stays a capture.
  Rejected: swallowing AltGr, starting the hold at the press and cancelling on a chord (cue and overlay would flash on every `@`).
- **Hold release flush.** At release a hold sends 800 ms of generated silence (kept out of the recording) to streaming servers that have no end-of-input message, while local sessions skip those frames and flush their right-context tail in one pass on `input_ended`; the hold pastes on the next final or after a session-reported wait: 250 ms, or 400 ms only for a decoder whose final re-hears the end of the stretch (Parakeet's); a tentative decoding stuck without a token replays its whole stretch (see Recognition). The session is told where the hold's audio ends, so only audio sent before the
  release is owed a result: a session is behind only while one of those frames has none, and a final ends the wait only once none is left.
  A decoder whose last words come out only after the silence past them (Nemotron Unified's) stays behind until the end of input is answered; one whose partials
  already carry them is caught up at release. Only a session still behind past that wait shows "Finishing…"; it keeps the hold waiting up to 15 s, then the hold pastes what it has and says the end may be missing. Why: a
  streaming recognizer emits a word only after audio past it, so an early final used to cut a lagging hold short;
  feeding Nemotron Unified release silence forced several full GPU passes instead of one right-context lookahead. Rejected: one longer wait for every recognizer; a fixed tail; an end-of-stream message
  (a protocol change); pasting at the wait and only warning; more left context or a global mel; counting the flush as owed for every decoder.
