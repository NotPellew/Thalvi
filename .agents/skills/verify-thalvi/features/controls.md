# Listening controls

The user can pause and resume listening, start a capture with a hold key, and
cancel any capture; the overlay at the top of the screen shows a capture while
it runs and hides when Thalvi is idle or paused.

Spec: `.github/scripts/e2e-linux` (Hyprland, `e2e/hyprland/interrupts`) covers pause, a sound server restart while idle, cancel during a hold and while the final is awaited, and a clean quit. Toggle, the Settings switch, Copy audio and Record audio remain manual. So does everything under [Keys on GNOME](#keys-on-gnome): the shortcut tests in `thalvi-desktop` answer as GNOME's portal does but press no key.

## Sub-features

- `controls-pause` pause closes the microphone and drops a running capture; resume reopens it; toggle flips between them.
- `controls-hold` holding the dictate key (F9) captures while it is down; Write has no default key.
- `controls-gnome-keys` on GNOME the user sets the keys up once in GNOME's dialog; they then work like the keys elsewhere, also after a restart.
- `controls-audio` the Record audio key (F10) records while held, then pastes a WAV into the window bound at key-down, or only copies it for terminals, skipped apps or with paste off.
- `controls-cancel` cancel ends a capture without delivering anything.
- `controls-overlay` the overlay shows the live wave during a capture, a label while loading or working, and **FAILED** or **NOT SENT** with a reason on failure.

## How to get to it (user POV)

- Tray: **Pause listening** / **Resume listening**, **Cancel capture**, **Settings…**, **Quit**. The rig has no tray; `ctl` sends the same requests.
- Default keys: Dictate and Record audio, F9 and F10 on Hyprland, Alt+Z and Alt+X on Windows; Settings → **Listening & keys** → **Keys**.
- GNOME: the same F9 and F10, after **Set up keys in GNOME…** in that list. GNOME's own Settings changes them under Apps → Thalvi → Global Shortcuts.
- Settings → **Listening & keys** → **Right now** → **Listening** switch.
- Spoken ending **never mind** cancels a wake capture.

## Driving it with the rig

Preconditions:

- Baseline from [README.md](README.md); `ctl state` shows `listening`, `paused: false`, overlay `hidden`.

- **Pause.** `$H ctl $R pause` replies `took_effect: true`; `ctl state` shows `state: paused`, `paused: true`, overlay `hidden`. A second `pause` replies `"error":"Thalvi is already paused."`, `took_effect: false`.
- **Toggle back.** `$H ctl $R toggle` replies `took_effect: true` (its `state` can read `loading` for a moment); `ctl state` then shows `listening`.
- **Hold.** Take `$H shot $R base`, count `desktop_transcription_ready` in `$MET`, then `$H ctl $R hold-start` and `$H burst $R hold 12 0.03`. Wait under `timeout 10` for a new ready event; `ctl state` shows `capturing`, overlay `listening`, and the frames show the overlay at top centre.
- **Cancel.** `$H ctl $R cancel` replies `took_effect: true`, then **always** `$H ctl $R hold-end` (it replies `No capture is being taken.` and still releases the simulated key).
- **Proof.** A new `desktop_capture_flow` with `outcome: cancelled`, `source: microphone`; `$R/out/typed.txt` unchanged; `ctl state` back to `listening`, overlay `hidden`.

### Keys on GNOME

A `$H up "$R" --gnome --offline --size 1280x900 --models ...` run (see [desktop.md](../desktop.md)) with no config, so no key is set up. Start the app with `$H app-start "$R" BIN --hosted --env APPIMAGE=/home/rig/app-bin`: the portal gives keys only to a caller it can identify, and Thalvi writes an app menu entry only for an AppImage. `G` is `$H gnome "$R"`.

- **Before.** `$H ctl "$R" show`, then focus the window with `G down Alt_L`, `G key Tab`, `G up Alt_L`. Tab to **Listening & keys** and on to the **Keys** list. Both rows end in **not set up**, and holding F9 with `G down F9` starts nothing.
- **Set up.** Press **Set up keys in GNOME…**. `G windows` lists **Add Keyboard Shortcuts** with one line per row. Choose **Add** with `Tab` three times and `Return`. The rows change to **set in GNOME**, and `$R/home/.local/share/applications/thalvi.desktop` exists.
- **Hold.** Set the clipboard with `G clip-set cleared`. Then `G down F9`, wait for a new `desktop_transcription_ready` in `$MET`, `say` a clip, wait for its `played NAME` in `$R/out/mic.log`, and `G up F9`. `G clip` prints the words. `$MET` has `shortcuts_session`, `shortcuts_bind` and `shortcuts_key` with `outcome: ok`, and one `desktop_hold_end` with `released`.
- **Restart.** `app-stop`, then `app-start` as before. `G windows` never lists the dialog, and Hold passes again.
- **Change a row.** Set Key 1 to **Toggle**. GNOME asks again; `Escape` leaves **GNOME gave Thalvi no keys, because its dialog was closed without Add.** and the button. Set up again, then one `G key F9` starts and the next one ends the dictation.
- **Release with Shift down.** Hold F9, speak, then `G down Shift_L`, `G up F9`, `G up Shift_L`. GNOME reports no release. The words arrive about 3 s after the repeats stopped, `ctl state` leaves `capturing`, and `shortcuts_key` says `lost`. The same goes for the overview: tap `Super_L` during the hold and let F9 go there.
- **Press again after a lost release.** Release with Shift down again, `$H ctl "$R" cancel` within 3 s, and hold F9 at once. It dictates.
- **Let the modifier go first.** Add a Hold row on Ctrl+Alt+D and choose **Add**. Hold it, speak, and release Ctrl before D. The words arrive about 1 s later and `shortcuts_key` says `lost`. Tap it for 0.1 s with Ctrl up first: the capture ends about 1.5 s later.
- **Tap a Toggle twice, modifier first.** Set that row to **Toggle**. Tap it with Ctrl up first, wait 1.2 s and tap it the same way: the second tap ends the dictation.
- **Stall GNOME Shell.** Hold F9, `say` a clip and, while it plays, pause the shell with `$H hosted "$R" bash -c 'P=$(pgrep -x gnome-shell); kill -STOP $P; sleep .3; kill -CONT $P'`. The late key repeat splits the hold once (known limit): the clipboard has only the words before the pause, the overlay adds **A dictation is already running, so pressing the key started nothing.** to **Copied**, and `$MET` has one `desktop_hold_start` with `ok` and one `refused`. More of them mean that every repeat counts as a press. The overlay state in `ctl state` shows only `delivered`, so take a `shot` right after the pause.
- **Key repeat off.** `$H hosted "$R" gsettings set org.gnome.desktop.peripherals.keyboard repeat false`. A 5 s F9 hold lasts until its release. After a release with Shift down nothing tells that the key is up, so the hold lasts until the next press, **Cancel** or a capture limit. Set it back to `true`.
- **Change in GNOME.** **Change in GNOME…** names the page on GNOME 50, which has no dialog for it. Open it with `$H hosted "$R" env -u GSETTINGS_BACKEND gnome-control-center applications thalvi` (with the rig's keyfile backend the page lacks **Global Shortcuts**). A key set or cleared there shows in Thalvi's list at once and works.
- **Lose the portal.** During a hold, end `/usr/libexec/xdg-desktop-portal` with `$H hosted`. The hold ends, the list says **GNOME stopped reporting Thalvi's keys.** and **Set up keys in GNOME…** brings the keys back without a dialog. Repeat with `xdg-desktop-portal-gnome`.
- **Lock.** `G lock` during a hold. Nothing is delivered, and after `G unlock` Hold passes again.

### Record audio

Use offline Hyprland with a synthetic microphone. Start with the baseline recognizer. An unreachable [realtime entry](../desktop.md#a-self-hosted-recognizer) also works for checking independence from recognition. Use the default second row (**Record audio**) under **Listening & keys**, or set a row to it. Wait for `ctl state` to report `listening` before pressing the key. After a failed speech capture the recognizer can report `ready` while the microphone is closed. Run Doctor, pause and resume, then check for `listening` again.

- **Record.** Run `$H ctl "$R" key 1 down` for the audio row. With live drafts off, verify **Recording audio**, a continuous jade ribbon and no release instruction. Play a [padded tone](clipboard.md) with `say`, wait for the matching `played NAME` in `$R/out/mic.log` (use the `QUEUED=NAME` from this call) and release with `$H ctl "$R" key 1 up`.
- **Copy.** Turn off **Paste recordings** under **Recorded audio**. Record and verify the Ctrl+V instruction. Read `$H sh "$R" wl-paste -n --type text/uri-list` and check the referenced WAV inside the sandbox for the tone. Check that no transcription, text delivery or history entry occurred. Ctrl+V in an offline composer should add one removable WAV beside the existing text. Remove it and verify the draft is unchanged.
- **Paste.** Turn **Paste recordings** back on and check its warning about upload before Send. Focus an offline composer with existing text (an isolated offline T3 composer, or a browser page with a file drop). Record as above and release without pressing Ctrl+V. Check **Paste requested · Check the app**, one removable WAV matching the clipboard file byte for byte, unchanged text and no send. Never test with a real recording or a connected environment.
- **Copy only.** Focus a terminal, record and release: no input, **Audio copied** and a new WAV on the clipboard. Add the composer's app with **Add the app you're in now** under **Don't paste in** and repeat; remove it afterwards.
- **Fallback.** Switch windows while holding. Verify no focus change or input on release, **Not pasted** and a new WAV on the clipboard. Cancel another hold and check the clipboard stays unchanged.
- **Local preview.** Repeat offline with Nemotron loaded and the live draft enabled. Speak a synthetic phrase. Check the jade waveform and **Audio only · Preview** before the first word and throughout speech. Check that jade ribbons drift gently in silence, rise visibly with soft speech and lift farther on louder syllables without jumping sideways. Check that the ribbons fill the strip without a separate dot. In Plain and Neon, check the moving edge light during speech and blue ribbons for dictation. Check for changing words without a typing cursor or release instruction. Verify that only the WAV is copied, the transcript stays out of Settings, history and recordings, and Cancel or release clears the words. Disable live drafts and repeat to check recording without words.
- **Server dictation.** Seed `parakeet_tdt_v3`, leave its on-device entry inactive and select an offline loopback realtime fixture. After the local speech load succeeds, repeat. Check for changing words and a WAV. The server may see word-list handshakes but must receive zero audio frames. Use Dictate as a positive control for audio frames. Remove a model file from the isolated home, restart and verify recording without words or a download.
- **Cancel and expire.** Repeat with Cancel before release. The clipboard should be unchanged. Track the file from the successful copy until it disappears after five minutes. Make a fresh copy for the separate quit-before-expiry check. See [Clipboard](clipboard.md) for timing, interrupted writes and startup cleanup.

## Layout and timing

| Screen (checked when it first appears) | Layout: elements checked | Wait: action → awaited element, normal, limit | Fallback signal |
|---|---|---|---|
| Overlay during a hold (Hold) | the overlay lies wholly inside the screen at top centre, by screenshot, at 1920×1080 only | `ctl hold-start` → the overlay's interior differs from `base` (crop about x 800–1120, y 30–85 on a 1920×1080 run), 0.33 s, 1.3 s | overlay **Speech model not ready — Settings** and `desktop_capture_flow` `reason: not_ready` |

Measured 2026-11-20: 0.33 s for the first hold after start, 0.15 and 0.16 s
after. Smaller screens are unverified for the overlay.

## Gotchas

- Compare only the overlay's interior: a crop that includes a window border changes when focus moves and gives a false early hit.
- Pair every `hold-start` with `hold-end`, also after `cancel` or a failure; otherwise the next start looks like a repeated key-down and nothing starts.
- `ctl status` gives the tray's short class; `ctl state` gives the phase, `paused`, overlay and recognizer. Neither contains dictated text.
- Pause, resume and toggle wait up to 3 s for the change to take effect and then reply with a no-effect error.
