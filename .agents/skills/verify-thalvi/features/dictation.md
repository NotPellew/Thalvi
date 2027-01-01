# Dictation

The user says the wake phrase, dictates, and ends with a spoken ending such as
**Finish dictation**; Thalvi recognizes the words and delivers them, without
the ending, into the window that had focus when the capture began.

Spec: `.github/scripts/e2e/gnome/appimage-smoke` with `THALVI_SPOKEN_ENDINGS_OUT` covers spoken endings in the packaged app. `.github/scripts/e2e-linux` covers Hyprland keybind dictation and recovery after recognizer failures. The exact file-to-victim journey and timing below remain manual, and so does the GNOME permission dialog.

## Sub-features

- `dictation-wake` the wake phrase starts a capture (a hold key does too: [controls.md](controls.md)).
- `dictation-recognize` the on-device model turns speech into text as it arrives.
- `dictation-ending` **Finish dictation** ends the capture after a short quiet and is removed from the text.
- `dictation-deliver` the text is pasted into the focused window (GNOME by default: copied, with **Copied — press Ctrl+V to paste**).
- `dictation-cut-short` a speech server reply marked `lengthStop` pastes the text and adds **Cut short: the recognizer repeated itself.** to the done notice.
- `dictation-gnome-permission` with pasting on, GNOME asks for permission; a dialog nobody answers goes away after a minute, and the next paste asks again.

## How to get to it (user POV)

- Say **Hey Thalvi**, speak, say **Finish dictation**.
- Hold the dictate key (F9 on Hyprland), speak, release.
- Settings → **Paste & actions** → **Ending phrases** lists the ending phrases.
- GNOME: Settings → **Paste & actions** → **Paste into the focused window (at your own risk)**, then dictate and leave the **Remote Desktop** dialog alone.

## Driving it with the rig

Preconditions:

- Baseline from [README.md](README.md); `ctl state` shows `listening` and recognizer `ready`.
- A fixture as desktop.md (Feed a file) describes, made from Piper `en_US-ryan-high`: `Hey Thalvi.`, 1 s silence, a distinctive sentence, 0.8 s silence, `Finish dictation.` synthesized with `--length-scale 1.25`, 1.5 s silence; 16 kHz mono PCM16 under `/var/tmp`. Record its SHA256.

- **Give it a target.** `$H victim $R`, wait for `title: victim` in `$H hypr $R clients`, then `$H hypr $R dispatch focuswindow "title:^victim\$"`.
- **Dictate.** Note the count of `"call":"deliver"` lines in `$MET`, then `$H ctl $R feed /var/tmp/thalvi-rig/<fixture>.wav`. It replies when the last frame is fed, with `took_effect: true`.
- **Wait for delivery.** Under `timeout 20`, wait for the deliver count to rise.
- **Proof.** `$R/out/typed.txt` ends with the sentence and no ending phrase. `$MET` has a new `desktop_transcription_ready` (`ok`), `desktop_capture_flow` with `outcome: ok`, `route: paste`, `source: file`, and `desktop_host_call` `call: deliver` `ok`. `$R/home/.local/share/thalvi/recordings/<date>/<time>/text.txt` holds what was heard.

### The GNOME permission dialog

A `$H up --gnome --offline --models ...` run with `$R/out/portal.ready` and `"gnome_paste":true` in the config. The portal refuses a client from another sandbox, so the app runs in the compositor's.

- **Start.** Copy the build's binary and its `.so` files to `$R/home/`, the config to `$R/home/.config/thalvi/desktop.json`, and write the binary's path to `$R/app.bin` for `ctl`. In managed commands: `$H hosted $R /tmp/thalvi-gnome-rig.py victim /tmp/out/victim-focus.log`, then `$H hosted $R /home/rig/thalvi-desktop`.
- **Leave it unanswered.** Feed `.github/scripts/e2e/fixtures/dictation-feed.wav` (copied under `/var/tmp`). `$H gnome $R windows` lists **Remote Desktop**; 60 s later it is gone, `$MET` has `portal_start` `error` and the overlay says **Nothing was pasted — Settings**.
- **Nothing is left open.** `$H hosted $R gdbus introspect --session --dest org.freedesktop.portal.Desktop --object-path /org/freedesktop/portal/desktop --recurse --only-properties` lists no node below `session/` or `request/` that names `thalvi`.
- **Ask again.** Once `ctl status` is `listening`, feed the clip again: the dialog is back. Grant it with the keys in [desktop.md](../desktop.md#gnome-remotedesktop-portal-issue-104-route); `$R/out/victim.txt` holds the text, and 15 s later the session is gone too.

## Layout and timing

| Screen (checked when it first appears) | Layout: elements checked | Wait: action → awaited element, normal, limit | Fallback signal |
|---|---|---|---|
| Overlay while capturing (Dictate) | the overlay lies wholly inside the screen at top centre, by screenshot, at 1920×1080 only | end of the spoken ending → text in `typed.txt` (the deliver metric's `ts_ms` minus (feed start + the ending's end offset in the clip)), 1.63 s, 6.5 s | `desktop_capture_flow` `outcome: failed`; overlay **Speech model not ready — Settings** (`reason: not_ready` after its 8 s readiness bound) |

Measured 2026-11-20: 1.63, 1.53, 1.51 s; the clip's ending ends 6.07 s in.
Smaller screens are unverified for the overlay.

## Gotchas

- At normal speed the Ryan voice's `Finish dictation.` was heard as `Finish vacation` and the capture stayed open; `--length-scale 1.25` ended it 7 of 7 times. Close a capture that never ends with `ctl cancel`.
- `ctl state` shows `copy_error: true` when a cue fails in a run without a working output: the cue sound fails on the null audio device (`Audio feedback failed. Check the output device. The capture continues.`). It is not a delivery failure.
- Check `desktop_ready_cue` and `desktop_end_cue` for the cue outcome. A private PipeWire sink can play cues silently.
- The text has no trailing space; repeated runs run together in `typed.txt`. Compare the tail.
- Mutter keeps a `Session/uN` object for every dialog that was not granted, also after **Cancel**. It never started and refuses keys; it is the GNOME backend's, not Thalvi's.
- `--hosted` is required for delivery: Thalvi finds the target window by PID.
