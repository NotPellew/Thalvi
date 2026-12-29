# Try app

Starts the checked-out commit's real app with test settings, reads and presses
its Settings controls, feeds a WAV and restores everything afterwards, on
Hyprland, GNOME and an opted-in Windows desktop.

Spec: `try-app.test.sh` covers arguments, AT-SPI control matching, check
failures, stale builds and down after an interrupted up with stubs;
`try-app.test.ps1` covers the Windows journal, lock, clipboard, build log and
restore with a stub app.
Real desktop runs (Settings toggle, feed, Windows restore and the two-up lock)
remain manual on the rigs; this suite leaves out physical microphone and paid
services.

## Sub-features

- `try-check` checks the machine and names each missing tool, model or opt-in with its fix.
- `try-up` builds the commit if stale, starts it with test settings, opens Settings and prints commit and binary SHA256.
- `try-look` prints state and the Settings controls as kind, name, value and on/off, and saves a window-only picture.
- `try-controls` presses a control by its exact name and types into a text field or drop-down; no or several matches exit 1 listing names.
- `try-feed` plays a WAV into a scratch window and prints the arrived text (sending Ctrl+V on GNOME).
- `try-down` stops everything the run started, including an `up` that still builds or was interrupted, and restores Windows state.

## How to get to it (user POV)

From the repository root, run `bash .agents/skills/verify-thalvi/scripts/try-app` with `check`, `up`, `look`, `press NAME`, `type NAME TEXT`, `feed WAV` or `down`.
On Windows the same commands work from Git Bash after the opt-in marker in
[windows.md](../windows.md).

## Driving it with the rig

Preconditions: `bash .agents/skills/verify-thalvi/scripts/try-app check` exits 0.
Linux uses `thalvi-desktop-rig up --controls` and the shared models under the
rig base; Windows needs an unlocked opted-in desktop session.

1. `up` (or `up --desktop gnome`): note the commit and binary SHA256, and the expected `failed` / `Microphone not connected` state with the default test settings.
2. `look`: read the controls and open the saved picture of the Settings window only.
3. `press "Overlay & sounds"`, `look`, `press "Wake sound"`, `look`: the second `look` shows `Wake sound  on`; the run's `desktop.json` has `cues.wake: true`.
4. `press "Nope"` on History & privacy: no match exits 1 and lists the control names. `press "Spoken formatting"` twice: the page has a switch with its button's name, so the second one exits 1 and lists both.
5. `press "History & privacy"`, `type "Entries to keep" 50`, `look`: the field shows 50, not 20050.
6. `feed .github/scripts/e2e/fixtures/dictation-feed.wav`: prints `The blue umbrella`; GNOME notes that it sent Ctrl+V into the scratch window.
7. `down` twice: the second is a no-op; then `check` still exits 0.
8. `up` in the background after a source changed, then `down` while it builds: `down` prints `stopped the up that was still running`, the build ends and no app starts.

Run on Hyprland and GNOME. **Not run on Windows**: no opted-in PC was online. Only
`up` as far as reading the controls, and `down`, were tried there, under Wine with a stub app.

## Layout and timing

`look` saves a window-only screenshot at `<run>/out/look.png` on Linux and in the
worktree state folder on Windows. Linux `up` returns once state is ready,
Settings has focus and controls appear; `look` makes a picture of the focused
Settings window (GNOME `ScreenshotWindow`) or its client rectangle (Hyprland
`grim -g`). Linux `check` builds nothing and ends within a minute.

## Gotchas

- Default test settings hold no key or server address and no physical microphone is opened; the microphone failure in `state` is expected and `feed` still works.
- `feed` needs a WAV that starts with the wake phrase (`Hey Thalvi`) and ends with an ending phrase such as `Finish dictation.`
- On Windows `down` restores settings, history, recordings, metrics, models, the startup entry, clipboard and the resident app, but not WebView2 data in `%LOCALAPPDATA%\dev.thalvi.desktop`.
- `up --config FILE` refuses Windows files with `api_key` or `"key": "keyring"`; the app writes beside its config, so `try-app` passes a copy.
- About one Hyprland start in ten hangs without a monitor on a busy machine; `up` gives up after 30 s and starts the rig again, up to three times.
- A second `up` in the same worktree replaces its running app; on Windows one from another worktree waits.
- On Windows `up` refuses a clipboard holding a format it cannot restore (pictures, files, RTF, text and HTML are restored).
- `look` opens a drop-down briefly to read its selected option and closes it; `type` selects the named option and exits 1 listing the options when there is no match.
