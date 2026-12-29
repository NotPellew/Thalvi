# Wake and capture

How a capture starts and ends.

- **One wake head, endings select the capture route.** Whole-text `open_url` and `focus_app` phrases and `open <host>` run as tasks without an ending.
  Why: a complete command needs no ending. Rejected: keeping a saved conversation head unused.
- **Wake context.** Every wake head takes 16 embedding frames. Why: first-frame
  inference with upstream startup and reset history. Rejected: longer contexts that need more warm-up.
- **Quiet wake floor.** A wake whose last 1.28 s (the head's 16 frames) peaked below 1,500 as a
  sample magnitude starts nothing and is recorded as `desktop_wake_refused`. Why: heads score speech
  alike at any volume; RMS never separated real from false wakes.
  Rejected: a floor per microphone, the last few frames.
- **Wake heads chosen by name or path, downloaded pinned.** Each head is a catalog
  name or a local `.onnx` path with its own threshold; catalog files download on first
  use into user data and must match their SHA-256. Why: users change a
  phrase without a rebuild, and we never re-host CC BY-NC-SA heads. Rejected: bundled models.
- **Capture starts after the wake cue.** Dictation plays the wake cue at once and sends
  only later speech, buffered while the recognizer connects; confirmations wait for ready,
  then the cue. Why: wake audio leaked the phrase into live transcripts.
  Rejected: pre-wake audio, cutting it at the wake, stripping the phrase.
- **Silence commits capture.** Paste waits 0.7 s of speech silence, submit and tasks 2.5 s by default (0 to 5 s each); a final arms an ending and holds audio back; a partial arms it after 240 ms quiet and keeps audio flowing so a final can settle it; "never mind" acts alike, "scratch that" only from finals.
  Recognized speech cancels an ending; local speech pauses it, submit and task until on-device models decode 2 s past it. Submit confirms its target, and a whole-text command waits the task pause. Buffered Paste and Write use the pre-upload pause; buffered Submit and Task start theirs after the upload final; controls still cancel. A Task ending whose text is no task pastes the whole capture, phrase included, after the task pause.
  Why: paste is undoable, submit and tasks reach others; realtime servers sent no final during the pause. Rejected: one fixed pause, a second spoken yes,
  a local ending spotter (#806), server-side endpointing only.
- **Musical earcons.** Five switchable cues share one output stream, paused between and rebuilt on device change or error; the mic drops frames only during playback, except a hold's start cue. Accepted delivery waits for final text while its cue keeps playing; submit and task pauses and confirmation stay.
  Why: contours explain capture state, opening output delays cues, and an undoable paste need not wait. Rejected: running silence, one beep for all, a post-delivery cue.
- **Silent microphone.** 2.9 s without audio after its first replaces it. Why: ALSA hides a PipeWire restart (#1177).
- **A screen lock ends a recording.** As with a lost microphone, the words so far become the last dictation. Paste-last's list closes. Nothing starts or is delivered, not even the rest of a paste, until the unlock, when the notice shows and a stopped audio recording is copied.
  Why: nobody sees it there, and key releases get lost there, so the return lets held keys go. Rejected: resuming, a setting, closing the microphone (delays the next press).
- **Keybind modes.** Each row binds one unique key. Dictate and Write can Hold, Toggle, Start or Stop. Each action needs a start and an end. Only a key or `cancel` ends a key capture; delivery uses its starting action. Immediate text captures keep 480 ms of pre-roll.
  Hyprland gets binds by `hyprctl` (`bindrti` for Hold and paste-last release, else press), until quit, over reloads. The picker submap orders keys and release on one socket. Beside a user's bind they respell the key; another Thalvi's bind refuses it. Windows consumes matched keys, except AltGr below.
  GNOME gets one portal shortcut per row from **Set up keys in GNOME** and each change of rows; a start restores only granted rows. GNOME owns the key. A Hold also ends once repeats are overdue: by 1 s with a modifier, 3 s without (any other key stops them).
  Why: plain release binds get lost, `RegisterHotKey` sees no release, `unbind` takes a whole spelling, user-config binds go stale when Thalvi moves, GNOME loses releases when modifiers changed or its overview opened.
  Rejected: one mode per action, spoken endings, start-only rows without a stop, Ctrl+Z/Y, user-config binds, modifier checklists.
- **A slip never costs the next press.** After a hold that heard nothing, holding again cuts the error cue and dictates.
  Why: the cue muted the mic and refused the key. Rejected: no cue after a tap.
- **Record audio is a default Hold key.** The defaults are Dictate and Record audio; Write has none. Keep only microphone frames published during the hold. Release copies a temporary WAV and [pastes it](delivery.md); Cancel discards it. A loaded on-device stream may preview words in the overlay only. Skip history and recording logs.
  Why: opting out is a switch or removing the key. Rejected: no default audio key, pre-roll that includes private speech, submitting on release.
- **Audio-only preview.** With a Record audio key, overlay and draft enabled, reuse the active local transducer. For server or Whisper, warm the first configured catalog transducer with complete CPU files.
  Preview only if ready at key-down; drop on release, cancellation, failure or lag. Only original PCM reaches the clipboard.
  Why: recording must work offline without waiting for a model. Rejected: connecting to a speech server, downloading a preview model, waiting for a final.
- **Wake words are a switch apart from listening.** `wake.enabled` turns spoken activation off while listening stays on: the engine skips the wake model, hold keys work, and keyboard-only is its own status. Why: pausing also refuses the hold keys. Rejected: pausing instead, unloading the wake model.
- **AltGr alone may be a keybind key on Windows.** `AltRight` bound alone in any mode works; AltGr with another key is a chord that types, so the hook starts the keybind only after 0.2 s alone, keeping the audio from the press. Why: swallowing AltGr breaks typing on layouts that have it. Reversible: a capture started by AltGr and a second key stays a capture.
  Rejected: swallowing AltGr, starting at the press and cancelling on a chord (cue and overlay flash on every `@`).
- **Hold release flush.** At release a hold sends 800 ms of generated silence (kept out of the recording) to streaming servers that have no end-of-input message, while local sessions skip those frames and flush their right-context tail in one pass on `input_ended`; the hold pastes on the next final or after a session-reported wait: 250 ms, or 400 ms only for a decoder that re-hears the end of the stretch (Parakeet's); a tentative decoding stuck without a token replays its whole stretch (see Recognition). Only audio sent before the release is owed a result: a session is behind while one of those has none, and a final ends the wait once none is left.
  A decoder whose last words come out only after the silence past them (Nemotron Unified's) stays behind until the end of input is answered; one whose partials
  already carry them is caught up at release. Only a session still behind then shows "Finishing…", up to 15 s, then pastes what it has and says the end may be missing. Why: a
  streaming recognizer emits a word only after audio past it, so an early final cut a lagging hold short;
  release silence cost Nemotron Unified several full GPU passes instead of one lookahead. Rejected: one longer wait for all; a fixed tail; an end-of-stream message
  (a protocol change); pasting at the wait and only warning; more left context or a global mel; counting the flush as owed for every decoder.
