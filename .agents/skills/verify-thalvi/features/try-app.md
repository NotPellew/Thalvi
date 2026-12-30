# Try app

Run the checked-out app in an isolated Hyprland or GNOME desktop, drive its
Settings controls and check where dictated text arrives.

Spec: `try-app.test.sh` uses stubs to cover arguments, control matching,
missing prerequisites, stale builds and teardown during startup. Check the
real app on both desktops with the steps below.

## Sub-features

- `try-check` checks the machine and names each missing tool or model with its fix.
- `try-up` builds the commit if stale, starts it with test settings, opens Settings and prints commit and binary SHA256.
- `try-look` prints state and the Settings controls as kind, name, value and on/off, and saves a window-only picture.
- `try-controls` presses a control by its exact name and types into a text field or drop-down. A missing or ambiguous name exits 1 and lists the controls.
- `try-feed` plays a WAV into a scratch window and prints the arrived text (sending Ctrl+V on GNOME).
- `try-down` stops everything the run started, including an `up` that still builds or was interrupted.

## How to get to it (user POV)

From the repository root, run `bash .agents/skills/verify-thalvi/scripts/try-app` with `check`, `up`, `look`, `press NAME`, `type NAME TEXT`, `feed WAV` or `down`.

## Driving it with the rig

Start with `bash .agents/skills/verify-thalvi/scripts/try-app check`. The rig
needs its shared models and an accessibility bus. Use `check --desktop gnome`
for GNOME.

1. `up` (or `up --desktop gnome`): note the commit and binary SHA256, and the expected `failed` / `Microphone not connected` state with the default test settings.
2. `look`: read the controls and open the saved picture of the Settings window only.
3. `press "Overlay & sounds"`, `look`, `press "Wake sound"`, `look`: the second `look` shows `Wake sound  on`. The run's `desktop.json` has `cues.wake: true`.
4. `press "Nope"` exits 1 and lists the controls. Run `press "Spoken formatting"` twice. The second exits 1 and lists the two controls that share this name.
5. `press "History & privacy"`, `type "Entries to keep" 50`, `look`: the field shows 50, not 20050.
6. `feed .github/scripts/e2e/fixtures/dictation-feed.wav`: prints `The blue umbrella`. GNOME notes that it sent Ctrl+V into the scratch window.
7. `down` twice: the second is a no-op. Then `check` still exits 0.
8. `up` in the background after a source changed, then `down` while it builds: `down` prints `stopped the up that was still running`, the build ends and no app starts.

## Layout and timing

`look` saves a window-only screenshot at `<run>/out/look.png`. `up` returns once state is ready,
Settings has focus and controls appear. `look` makes a picture of the focused
Settings window (GNOME `ScreenshotWindow`) or its client rectangle (Hyprland
`grim -g`). Linux `check` builds nothing and ends within a minute.

## Gotchas

- Default test settings hold no key or server address and no physical microphone is opened. The microphone failure in `state` is expected and `feed` still works.
- `feed` needs a WAV that starts with the wake phrase (`Hey Thalvi`) and ends with an ending phrase such as `Finish dictation.`
- If the compositor times out, `up` retries automatically. The three attempts allow 30, 60 and 120 seconds.
- A second `up` in the same worktree replaces its running app.
- `look` opens a drop-down briefly to read its selected option and closes it. `type` selects the named option and exits 1 listing the options when there is no match.
